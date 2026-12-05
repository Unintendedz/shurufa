# Agent Note: 解码期多模态上下文热词偏置、声调感知消歧与扩词纠错学习

Status: implemented

## Problem

在完成[语音词表来源分层、常用词先验守门与润色管线归位](../bug-fix/2026-12-05-voice-vocabulary-homophone-guard.md)之后，常用词（如「直接」）虽不再被低频词库劫持，但真实听写中仍存在四类体验落差：

1. **解码器缺少上下文先验与实时偏置**：`LocalVoiceRequest.mm` 在 `TextStream` 初始化时硬编码 `_hotwordMode = @""`，使 `Qwen3-ASR-1.7B` 在声学解码阶段完全看不到用户手动录入的专有名词（如「知界」「知界教育」）以及屏幕当前上下文实体（如窗口标题或选区中的 `Antigravity`、`Codex`、`T3 Code`、`Pi Agent`），导致同音词或中英混说专名从源头认错。
2. **逗号拼接热词触发合并误识与低噪复述幻觉**：`textstream_worker.py` 过去以 `, ` 拼接热词，在模型系统上下文里易使相邻英文实体粘连（如 `Antigravity Codex`）或在微弱底噪下原样复述热词表。
3. **流式预览未实时规整且缺乏声调先验**：悬浮窗实时渲染的 `finalized` / `draft` 双态预览绕过了确定性规整与显式别名替换；同时 `hotwords::correct` 与 `vocabulary::select_prompt_terms` 仅比较无声调拼音，面对同拼音异声调竞争词条无法按声调重合度消歧。
4. **单字汉字纠错断链与常用词别名毒化风险**：用户仅修改 1 个同音错字（如「直界教育」→「知界教育」）时，原 `extract_edit_corrections` 因要求长度 `>= 2` 而直接丢弃；相反，若用户把「直接」改成「知界」，直接将「直接」写入 `aliases` 又会毒化所有正常语句；此外 `VoiceEditTracker.mm` 读取聚焦文本框前未复用惰性 AX 唤醒，Electron/浏览器窗口易丢失事后编辑事件。

## Decision

建立从音频解码前置偏置、流式实时规整、声调消歧到事后编辑扩词学习的四层闭环（完整实现细节见 [本地语音输入全链路管线](2026-11-23-local-voice-typeless-pipeline.md)）：

### 1. 解码期高置信上下文偏置与防复述门控

- **Rust 纯筛选与实体提取（`crates/client-providers/src/voice/vocabulary.rs`）**：新增 `extract_context_entities` 与 `select_asr_bias_terms`（默认上限 `DEFAULT_ASR_BIAS_TERM_LIMIT = 30`、硬上限 `40`）。仅吸纳 `source != "dictionary"` 的人工/自学习高置信自定义词，并与 `VoiceContextSnapshot` 中提取的窗口标题/选区/引号术语及英文品牌标识符（含如 `T3 Code`、`Pi Agent` 的紧邻大写双词组合）合并；遇到 `is_secure_field == true` 时硬清空为空。
- **C ABI 轻量通道（`crates/host-api/src/ffi/voice.rs`、`include/msime_client.h`）**：`msime_client_voice_vocabulary` 支持可选字段 `skip_user_dictionaries`、`context`、`asr_bias_limit`，在不扫描 SQLite 打字词库的前提下直接返回 `asr_bias_terms`。
- **TextStream 上下文装配与防复述过滤（`platforms/macos/src/voice/LocalVoiceRequest.{h,mm}`、`platforms/macos/textstream/textstream_worker.py`、`platforms/macos/src/input/InputController.mm`）**：`LocalVoiceRequest` 新增 `enableTextStreamBiasing` 与 `contextSnapshotJSON`，非密码框开启后经 `FetchTextStreamBiasTerms` 拉取最多 30 条偏置词传给 worker；`textstream_worker.py` 改为 `"\n".join(hotwords[:40])` 分行隔离实体，并新增 `is_prompt_echo_hallucination` 在 `_compose_preview` 与 `_commit_segment` 拦截「无连接词拼接的多热词复述列表」与「< 320 ms 瞬态底噪单热词复述」，同时完整放行正常时长专名与自然句。

### 2. 流式双态预览实时规整

- **`VoicePipelineHelper.{h,mm}` 与 `InputController.mm`**：新增 `MSIMEVoiceFormatStreamingPreview`，以 `mode = "dictation"` 与 `trailing_period_policy = "keep"` 调用 `msime_client_voice_postprocess`（携带 `qwen3-asr`、`appCategory` 与后台预加载的 `cachedVoiceVocabularyTerms`，并保留草稿前导空格）。`InputController` 在 `partialStateHandler` 对 `finalized` 与 `draft` 分别实时格式化后送入 `VoiceWaveOverlay::setFinalizedTranscript:draft:`。

### 3. 声调优先消歧与 `<vocabulary>` 纯净提示

- **`crates/client-providers/Cargo.toml` & `hotwords.rs`**：为 `pinyin` crate 启用 `with_tone_num_end` 特性，新增 `toned_readings` 与 `word_primary_tones`。`hotwords::correct` 改为按词长分组，在保持 `is_common_word` 与跨常用双字词边界保护的前提下，同长度多条候选按「已有精确词形 -> 声调匹配字数 -> 精确无模糊音节数 -> 词表顺序」择优。
- **`vocabulary.rs::select_prompt_terms`**：当模糊拼音窗口命中时按 `toned_readings` 重合字数追加 `+18/字` 分值，优先把声调最贴近的同音词选入 LLM 润色 `<vocabulary>`，且提示列表中始终仅输出规范词本身，不注入 `(pinyin)` 注释以免模型复述拼音。

### 4. 单字汉字扩词学习、常用词防别名毒化与追踪唤醒

- **`vocabulary.rs`**：`extract_edit_corrections` 对 1 字同音/近似声母汉字改写（排除虚词/语法粒子）调用 `expand_single_han_correction`，依据 `is_han_edit_separator` 与 `hotwords::is_common_word` 边界向左/右外扩为完整 `2..=4` 字短词（如「用直界教育」→「用知界教育」抽出「直界」→「知界」）。在 `learn_corrections_in_preferences_dir` 与 `apply_alias_and_casing_rules` 双重拦截命中 `is_common_word` 的纯中文别名：学习时仅保存 `canonical`（供 ASR/LLM 偏置）而置空 `aliases`，规则阶段同步忽略历史残留的常见词中文别名。
- **`VoiceEditTracker.mm`**：`DefaultReadFocusedFieldText` 在读取焦点属性前调用 `MSIMEWakeAXAccessibilityIfSupported`，确保浏览器与 Electron/Chromium 应用中的事后编辑同样能被采样捕获。

## Alternatives considered

- **直接复用原有 200 条打字词库 hotwords 送入 Qwen3-ASR `context`**：最强的理由是无需扩充 `msime_client_voice_vocabulary` 或提取屏幕实体。但 `Qwen3-ASR-1.7B` 把 `context` 放入系统提示词，百条级常见打字词不仅抬高首帧解码耗时、诱发低噪原样吐词，还会污染声学分布；故只筛选 <= 30 条高置信自定义词与当前屏幕动态实体。
- **在 LLM `<vocabulary>` 中为每条术语拼接 `(zhi1 jie4)` 声调注释以辅助大模型消歧**：最强的理由是提示词直观。但实测本地与云端润色模型偶尔会把括号注释一并抄进输出或触发反幻觉拒收；在筛选打分期消化声调权重而保持 `<vocabulary>` 纯净更稳妥。
- **按无条件最大长度向左/右贪婪合并单字改写周边的全部汉字**：最强的理由是不依赖常用词先验。但会把「今天学直界教育」错误合并成整句碎片（「今天学知界教育」）并导致别名永不命中；借助静态 `is_common_word` 与常见动词虚词边界切分可精确分离独立短词。

## Consequences

- **收益**：
  - `Qwen3-ASR-1.7B` 在流式首字预览阶段即可准确辨认 `Antigravity`、`Codex`、`T3 Code`、`Pi Agent` 及用户自定义专词「知界教育」，且不因 `", "` 拼接粘连英文实体或低噪复述热词列表。
  - 同拼音异声调热词竞态可通过声调匹配自然分出胜负；用户即使仅手改 1 个同音错字也能学到完整词条，且常见词「直接」彻底免疫别名毒化。
- **代价与约束**：
  - `pinyin` crate 多启用 `with_tone_num_end` 编译期数据表（仍在现有 `pinyin = "0.11.0"` 依赖内，不改变 `Cargo.lock`）。
  - 流式预览每次 `partial` 会经内存态 `msime_client_voice_postprocess` 进行微秒级纯文本规整，若未来扩充预览期规则必须维持其无磁盘 I/O 与幂等性不变。
  - 当前 `expand_single_han_correction` 仅针对语音事后局部改字（且受模糊拼音相关性与常用词边界约束），不会学习「的/得」等语法修改。
