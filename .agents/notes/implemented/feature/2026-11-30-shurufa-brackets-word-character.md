# Agent Note: Shurufa 的方括号用于以词定字，不再翻页

Status: implemented

## Problem

[Shurufa 对齐系统拼音的输入边界](../simplification/2026-10-29-shurufa-system-pinyin.md) 把候选导航定成固定策略：方括号和减号/等号都翻页，以词定字关闭，理由是避免以词定字抢走方括号。维护者实际只用减号/等号翻页，并且要用方括号以词定字（2026-11-30 明确要求：「[] 不要给翻页，我用 += 翻页，[] 用来以词定字」）。固定策略让这个能力无法打开：运行时偏好被强制覆盖，宿主的取值也是写死的。

## Decision

Shurufa 版的固定策略改为：以词定字开启并绑定方括号；翻页保留减号/等号、方向键、左右键和滚轮，方括号不再翻页。逗号/句号翻页仍然关闭。设置页依旧不提供这两组开关。

策略在两处写死，必须一起改，否则两边对同一个键的归属判断会不一致：

- Rust 侧 `apply_shurufa_input_policy`（`crates/host-api/src/lib.rs`）：`word_character.enabled = true`、`word_character.keys = Brackets`、`navigation.brackets = false`、`navigation.minus_equal = true`。同时写 `keys` 是因为旧配置文档里可能留着减号/等号的绑定，那会和减号/等号翻页冲突。
- macOS 宿主 `MSIMEAppearancePreferences`：Shurufa 版的 `-wordCharacterOptions` 固定返回开启加方括号，`-navigationEnabled:` 的固定集合去掉方括号。

以词定字的行为不变：候选窗显示时 `[` 取高亮候选的首个汉字、`]` 取末个汉字，连同已确认的字上屏并结束组字，不进学习。原有内核和 librime 路径（`RimeTyping` 的 `Action::SelectEdge`）都按这个语义实现。

## Alternatives considered

- **维持原策略（方括号翻页、关闭以词定字）**。最强的理由：系统拼音用方括号翻页，原笔记的目标是对齐系统拼音；少一个会抢键的功能。放弃原因：维护者明确不用方括号翻页，而以词定字是他要用的选字方式；减号/等号、方向键和滚轮已经覆盖翻页。
- **把两组键的归属做成设置项**。最强的理由：不同人习惯不同，原产品就是可配置的。放弃原因：Shurufa 是单用户产品，原笔记已经决定不显示这组开关以减少设置面；再加回来要恢复冲突校验和设置页控件，而需求只有一种取值。

## Consequences

- 候选窗显示时 `[` `]` 不再翻页；习惯用方括号翻页的操作会变成以词定字上屏一个字。
- 候选窗没有显示时方括号仍是标点，不受影响。
- 两处固定取值由各自的测试守住：`shurufa_tests.rs` 断言运行时偏好，`ShortcutTest.mm` 的 `TestShurufaCompositionPolicy` 断言宿主对 `[` `]` 发以词定字、对 `-` `=` 发翻页命令。
- 原笔记里「方括号翻页、关闭以词定字」两句不再成立，其余决定不变。
