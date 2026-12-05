# Agent Note: 语音词表来源分层、常用词先验守门与润色管线归位

Status: implemented

## Problem

在启用 `TextStream` 本地识别与 DeepSeek 上下文润色后，语音听写句中原本正确识别出的现代汉语高频词「直接」反复被篡改替换成冷门词「知界」（例如「都会被直接存到那个新的移动硬盘里面」变成「都会被知界存到……」）。本机实测激活的 300 条语音词表中，已有 8 条词条正对基础词频 `> 20,000` 的常用词构成同样的同音/模糊音无条件劫持。

根因在词表语义混同与管线顺序倒挂：

1. **弱证据打字词条直接进入无语境拼音硬替换**：librime 路径上仅偶然分段选出 1 次的词落入 `made_words.json` 并被 `rime_words.rs` 赋予 `10,001` 权重，随 `msime_user.db`（`10,000`）经 `msime_client_voice_vocabulary` 进入前 300 条语音词表；`vocabulary.rs` 对全部纯中文词条无差别执行 `hotwords::correct`。
2. **模糊音硬替换缺乏常用词先验与分词边界约束**：`hotwords::correct` 去声调且合并 `zh/z`、`ch/c`、`sh/s`、`n/l`、`an/ang`、`en/eng`、`in/ing` 等模糊读音后，只保护同在热词表内的词形，对现代汉语常用词（如词频 `509,135` 的「直接」）完全失明，也会跨词边界（如「一直结束」中的「直结」）腰斩相邻常用词。
3. **Pre-LLM 管线顺序倒挂**：`InputController.mm` 在调用大模型润色前先对 `rawText` 跑了带词表的确定性替换，再用被改错的文本去筛选 `prompt_hints`，于是 LLM 同时收到「知界」原文和排在第 0 位的 `<vocabulary>知界</vocabulary>`，把错词当专有名词锁死。

## Decision

围绕「词表语义分层、常用词先验守门、润色管线归位」重构语音词表消费链路，保留既有 C ABI 字段兼容，不依赖 `crates/engine` 运行时。

### 词表来源分层（Tier 1 vs Tier 2）

- **`crates/client-providers/src/voice/vocabulary.rs`**：`normalize_term_source` 扩展识别 `"dictionary"`。`build_vocabulary` 为来自 `pinyin_entries`、`english_entries`、`quick_phrase_entries` 且未命中用户自定义 `voice-vocabulary.json` 的词条统一标注 `source = "dictionary"`；同词形命中自定义词表时保留自定义 `source`（`""` / `"manual"` / `"auto_learned"`）。
- `apply_pinyin_hotwords` 仅对 `term.source != "dictionary"` 的自定义词条生效；来自 `made_words.json`、`msime_user.db` 与快捷短语的弱证据词条彻底退出无语境确定性拼音硬替换，仅通过 `select_prompt_terms` 注入 LLM `<vocabulary>` 提示，及参与显式 `aliases` / ASCII 大小写规整。后续多模态解码偏置、声调消歧、单字扩词学词与常用词防别名毒化保护见[解码期多模态上下文热词偏置、声调感知消歧与扩词纠错学习](../architecture/2026-12-05-voice-contextual-biasing-and-edit-learning.md)。
- **`crates/host-api/src/rime_words.rs`**：`voice_entries` 要求 `made.count >= 2` 才向语音词表导出，过滤仅偶然分段打出 1 次的临时拼句碎片。

### 常用词先验与双音节跨词边界保护

- **`crates/client-providers/src/voice/common_words.txt`**：从 `resources/rime.lock.json` 锁定的万象词库 `dicts/jichu.dict.yaml` 提取权重 `>= 8000` 的 `2..=4` 字基本区纯汉字常用词（9,963 条、约 81 KB），按 UTF-8 字节序升序去重，编译期通过 `include_str!` 编入 `hotwords.rs` 供 `binary_search` 零分配查询。来源与改编说明登记在 `resources/licenses/rime-wanxiang-dictionary-NOTICE.txt` 与 [third-party.md](../../../docs/third-party.md)，由 `scripts/test-voice-common-words.py` 校验有序性、必选/排除探针与万象数据源一致性。
- **`crates/client-providers/src/voice/hotwords.rs`**：`hotwords::correct` 匹配到窗口但未命中同长度精确热词（`exact_hotword.is_none()`）时增加两道守门：
  1. 原文窗口本身命中 `is_common_word(&span)` 时跳过替换，禁止用同音/模糊音热词覆盖现代汉语高频常用词（保留显式 `aliases` 通道供用户明确指定别名纠偏）；
  2. 双音节热词窗口跨在左右两个高频常用双字词边界上（`is_common_word(left_pair) && is_common_word(right_pair)`）时跳过替换，防止腰斩相邻常用词。

### 润色管线顺序归位

- **`platforms/macos/src/voice/VoicePolishClient.{h,mm}`** 与 **`platforms/macos/src/input/InputController.mm`**：`MSIMEVoicePolishRequest` 新增 `vocabularyTerms` 属性并在 `cleanAndFinishPolishedText:` 中透传给 `msime_client_voice_polish_clean`。开启 `MSIMEVoicePolishClient` 润色时（实时 `TextStream`/`local`/`doubao`、系统语音与离线存档重试三条路径），先以无词表的 `MSIMEVoiceRunPostprocess(..., nil)` 做空白/结巴/静音清洗作为送入 LLM 的输入，并以未受篡改的 `rawText` 筛选 `prompt_hints`；仅当关闭 LLM、润色失败或清洗拒收时才回退到带词表后处理的 `fallbackText`。旧版 `HTTPVoiceRequest` 测试注入分支保持原契约不变。

## Alternatives considered

- **在 `crates/host-api` 中仅清空本机脏词条或给 `made_words.json` 添加常用词黑名单**：无法阻止 `msime_user.db` 中已有数万条词库词通过模糊拼音污染高频常用词，且黑名单只拦 `made_words` 入库而拦不住既有词条，故必须从 `vocabulary.rs` 与 `hotwords.rs` 两层同时切断。
- **直接删掉 `hotwords::correct` 对所有纯中文词条的纠偏能力**：对在 `voice-vocabulary.json` 中手动添加的罕见人名/专用术语（`source = "manual"` / `"auto_learned"`），无 LLM 离线降级路径仍需基于拼音纠回同音错字；在保留 Tier 1 通道的同时加常用词与词边界先验，兼顾专业词纠偏与常用词零误伤。
- **从运行时 SQLite `msime-pinyin.db` 动态查询基础词频**：会让纯无状态 Rust 函数 `hotwords::correct` 反向依赖磁盘数据库、破坏多平台共享与 C ABI 纯函数不变量；静态编译 81 KB 升序词表既保持零 I/O 又具备 O(log N) 确定性行为。

## Consequences

- **收益**：`made_words.json` 单次误拼与 `msime_user.db` 中的冷门词不再会在无语境或 Pre-LLM 阶段覆盖「直接」「字节」「一直」「结束」等高频词；润色模型获得干净原文和真实相关术语提示，能够在上下文中正确消歧；离线降级路径上的自定义专有名词纠偏仍保有常用词护栏。
- **代价与约束**：`msime-client-providers` 二进制体积增加约 81 KB；万象基础词库权重 `< 8000` 的中低频词（如部分四字成语或专名）在用户显式加入 `voice-vocabulary.json` 时仍允许按拼音纠偏，需要由人工显式管理自定义词表。若未来升级万象 `dicts/jichu.dict.yaml`，须同步重新导出 `common_words.txt` 以通过 `scripts/test-voice-common-words.py` 对账。

## Verification

- `python3 scripts/test-voice-common-words.py` 验证 `common_words.txt` 严格有序、必含/必不含探针，并在 `target/rime/template/dicts/jichu.dict.yaml` 存在时与原始提取结果逐字节核对一致。
- `cargo test -p msime-client-providers --lib voice::` 验证 `hotwords::tests::common_words_and_word_boundaries_are_protected_from_homophone_hijack`（含「直接」「字节」「一直结束」与生僻同音「植界」）及 `vocabulary::tests::dictionary_source_terms_inform_prompt_hints_without_deterministic_homophone_overwrite`。
- `cargo test -p msime-host-api --lib` 验证 `rime_tests::made_words_reach_the_voice_vocabulary`（首次 `count == 1` 不导出，第二次 `count == 2` 导出且 `source == "dictionary"`）与 `ffi::voice` 契约全绿。
- `voice-polish-client-test` 验证 `vocabularyTerms` 在 `MSIMEVoicePolishRequest` 拷贝与 `cleanOutput` 调用链路上的透传。
