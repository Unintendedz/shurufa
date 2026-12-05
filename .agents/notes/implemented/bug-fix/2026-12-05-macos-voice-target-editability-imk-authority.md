# Agent Note: macOS 语音上屏激活 IMK 权威信号并支持惰性 AX 动态唤醒

Status: implemented

## Problem

在实机使用 macOS 语音输入向正在编辑的输入框上屏时，`T3 Code (Beta)`（`com.t3tools.t3code`）、`Telegram`（`ru.keepcoder.Telegram`）、`DeepSeek Harness`（`com.deepseek.dsh`）等应用即使光标已在输入框闪烁，也频繁被 `VoiceTargetEditability.h` 误判为 `MSIMEVoiceTargetEditableStateNotEditable`（`1`），从而拒绝调用 `insertText:replacementRange:`、将文本复制进剪贴板并弹出「当前位置无法直接输入，已为您复制」。

本机系统日志实证捕获 5 次连续失败均为 `voice_target_editability state=1 ax_trusted=1 front_match=1 focus_err=-25212 role=none`，暴露出三处系统性设计缺陷：

1. **丢弃了最接近真相的权威 `IMKTextInput` 输入信号**：`VoiceTargetEditability.h` 虽已读取 `[client selectedRange]` 写入 `input.clientSelectedRangeValid`，却在 `MSIMEClassifyVoiceTargetEditability` 全文完全未读该字段，也未读取 `attributesForCharacterIndex:lineHeightRectangle:`；只要 AX 焦点元素缺失或报错（如冷态未唤醒 Electron 返回 `kAXErrorNoValue (-25212)`，或 Qt/自绘终端返回 `kAXErrorAttributeUnsupported (-25204)`），就直接一刀切判为不可输入。
2. **惰性无障碍唤醒靠手工硬编码白名单**：`VoiceContextCapture.mm` 的 `EnableEnhancedUIForAppIfSupported` 依赖硬编码 16 个应用 `bundleID`，且仅设 `AXEnhancedUserInterface` 而未动态探测并开启 Electron/Chromium 通用的 `AXManualAccessibility`。刚启动尚未暴露无障碍树的 `T3 Code` 等应用因此持续停留在惰性态。
3. **场景分类表在 Rust 与 ObjC++ 双份漂移**：`VoicePipelineHelper.mm` 完整复制了一份 `polish_context.rs::classify_app` 的域/应用/浏览器名单，长期演化后两份清单已经出现遗漏与分叉（例如 `com.t3tools.t3code`、`com.deepseek.dsh`、`com.google.antigravity`、`app.zen-browser.zen`、`com.mimestream.mimestream` 未对齐）。

## Decision

围绕「IMK 权威信号优先兜底、惰性 AX 属性动态唤醒、场景分类收口至 Rust 单一事实源」重构目标可编辑性判定与场景分类边界：

### 动态无障碍唤醒（`VoiceContextCapture.{h,mm}`）

- 新增导出 `MSIMEWakeAXAccessibilityIfSupported(AXUIElementRef _Nullable app, NSString * _Nullable bundleID)` 替代静态白名单 `EnableEnhancedUIForAppIfSupported`：
  - 对 `nil`、空 `bundleID` 或命中 AX 防卡死黑名单直接返回 `NO`；
  - 动态探测 `AXUIElementIsAttributeSettable(app, CFSTR("AXManualAccessibility"), &manualSettable)`：若可写且当前值不为 `true`，写入 `kCFBooleanTrue`；
  - 当 `manualSettable` 为真、命中浏览器列表（`MSIMEIsBrowserBundleIdentifier` 同步补充 `app.zen-browser.zen`、`org.waterfoxproject.waterfox`、`io.gitlab.librewolf-community.librewolf`、`com.floorp.floorp`、`ai.perplexity.comet`）或 `bundleID` 包含 `electron` 时，按需启用 `AXEnhancedUserInterface`；
  - 以 `os_unfair_lock` 保护上限 256 的已唤醒 PID 集合：仅当本次向该进程首次下发唤醒写入时返回 `YES`，后续调用返回 `NO`，防止已唤醒应用在点击真实窗口标题栏时长期误触发瞬态豁免。

### IMK 权威输入信号与首次唤醒首帧守卫（`VoiceTargetEditability.h` + `InputController.mm`）

- `MSIMEVoiceTargetEditableInput` 与 `MSIMEVoiceTargetEditabilityProbeResult` 新增 `clientHasValidCaret` 与 `axJustWoke`（并将 `clientSelectedRangeValid` 暴露给诊断日志）。
- `MSIMEProbeVoiceTargetEditabilityDetailed` 除读取 `selectedRange` 外，同步探测 `[client attributesForCharacterIndex:0 lineHeightRectangle:]` 并通过 `MSIMEValidCaret` 校验是否持有有效光标矩形；在读取 `kAXFocusedUIElementAttribute` 之前调用 `MSIMEWakeAXAccessibilityIfSupported`。
- `MSIMEClassifyVoiceTargetEditability` 更新判定契约：
  - 当 `hasFocusedAXElement == NO` 时，若 `clientSelectedRangeValid || clientHasValidCaret` 为真，返回 `MSIMEVoiceTargetEditableStateUnknown`（交由与前台匹配的活跃 IMK 会话直接 `insertText:` 上屏），仅在 IMK 信号也无效（桌面、Finder 空白处、失去焦点）时返回 `NotEditable`；
  - 当 `axJustWoke == YES` 且 IMK 信号有效时，仅对 `AXWindow` / `AXApplication` 顶层容器角逐首帧建树瞬态返回 `Unknown`；`AXWebArea`、`AXStaticText`、`AXGroup`、`AXButton` 等显式只读或非文本节点即使浏览器桥返回了非 `NSNotFound` 的 `selectedRange`，仍严格判定为 `NotEditable`，守住「只读网页不静默吞字」不变量。
- `InputController.mm` 的 `voice_target_editability` 结构化日志追加 `imk_sel=%d imk_caret=%d woke=%d` 以供实机排障。

### 场景分类收口至 Rust 单一事实源

- **`crates/client-providers/src/voice/polish_context.rs`**：在 `classify_bundle_id` 与 `classify_app_name` 补齐 `com.t3tools.t3code`、`com.t3tools.t3code.beta`、`com.deepseek.dsh`、`com.google.antigravity`、`dev.warp.warp`、`com.mimestream.mimestream`、`bear`、`linear` 以及 `Zen Browser` / `Waterfox` / `LibreWolf` / `Floorp` / `Comet` 等。
- **`crates/host-api/src/ffi/voice.rs`** 与 **`crates/host-api/include/msime_client.h`**：新增 C ABI `msime_client_voice_classify_app`，复用 `polish_context::classify_app` 返回 `{"app_category": ...}`。
- **`platforms/macos/src/voice/VoicePipelineHelper.mm`**：删除重复维护的 ObjC++ `DomainMatches` / `ClassifyWebDomain` / `ClassifyBrowserTitle` / `ClassifyBundleID` / `ClassifyAppName`（173 行），`MSIMEVoiceInferAppCategory` 直接经 `CallHostJSON(msime_client_voice_classify_app, ...)` 查询唯一事实源。

相关管线见[本地语音输入全链路管线](../architecture/2026-11-23-local-voice-typeless-pipeline.md)与[语音词表防同音污染](2026-12-05-voice-vocabulary-homophone-guard.md)。

## Alternatives considered

- **继续往 `MSIMEIsCustomInputTargetBundleID` 与 `EnableEnhancedUIForAppIfSupported` 手工追加 `com.t3tools.t3code` / `ru.keepcoder.Telegram` / `com.deepseek.dsh`**：属于按症状打地鼠，每换一款新编辑器、Electron Beta 或 Qt 客户端都会再次失效；激活 `IMKTextInput` 内建权威信号与动态探测 `AXManualAccessibility` 后，新应用零维护成本即生效。
- **完全移除 `VoiceTargetEditability` 直接上屏**：会重新放行 Safari/Chrome/Arc 只读网页（其 IMK 桥仍可能返回合法选区导致 `insertText:` 表面成功实则静默吞字），破坏无丢字保证，因此必须保留基于 AX 角色与 `axEditableAncestor` 的只读网页拦截。

## Consequences

- **收益**：`T3 Code (Beta)`、`Telegram`、`DeepSeek Harness`、`Antigravity` 及未知自绘/Electron 客户端在不依赖静态白名单的情况下可正常触发无障碍唤醒并直接语音上屏；只读网页 `AXWebArea` 与桌面空白处继续安全降级剪贴板提示；Rust 与 macOS 宿主不再各自维护两份应用分类表。
- **代价与约束**：`VoiceTargetEditability.h` 依赖 `VoiceContextCapture.h` 导出的 `MSIMEWakeAXAccessibilityIfSupported` 及 `CandidatePlacement.h` 的 `MSIMEValidCaret`，测试二进制须同时编译 `VoiceContextCapture.mm` 并链接 `ApplicationServices`。若未来桌面客户端在刚启动后首帧返回 `AXWindow` 且多次打开后仍不更新 AX 树，`MarkPIDWokenOnce` 仅豁免首帧而后续落回精确 AX/无焦点判定。

## Verification

- `cargo test -p msime-client-providers --lib voice::`：验证 `polish_context` 对 `com.t3tools.t3code`、`com.deepseek.dsh`、`com.google.antigravity`、`app.zen-browser.zen`、`com.mimestream.mimestream` 等分类全部命中。
- `cargo test -p msime-host-api --lib`：验证 `msime_client_voice_classify_app` 对空指针拒绝及跨端分类契约。
- macOS CTest `voice-resilience` 与 `voice-context-capture`：验证未知自绘/惰性 AX 应用在无焦点元素时依据 `clientSelectedRangeValid`/`clientHasValidCaret` 正确分流 `Unknown` vs `NotEditable`、首次唤醒瞬态 `AXWindow` 豁免、非首次唤醒 `AXWindow` 拦截、以及浏览器只读 `AXWebArea` 不受 IMK 信号豁免。
