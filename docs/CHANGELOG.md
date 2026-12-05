# 变更记录

Shurufa 从水杉输入法 tag `fork-point/msime-2026-10-27` 分出来之后的改动，按 `git log` 整理。没有版本号，也不发版：`main` 上的最新提交就是我在用的那一版。更早的历史是水杉的，见上游仓库。

## 2026-12-05

- **解码期多模态上下文热词偏置、流式双态实时规整、声调感知消歧与扩词纠错学习**：打通本地 ASR 解码前置偏置到事后编辑自学习的四层语音识别准确率增强架构：
  1. **解码期高置信上下文偏置与防复述门控**：在 `vocabulary.rs` 与 `msime_client_voice_vocabulary` 新增 `skip_user_dictionaries`、`context`、`asr_bias_limit` 与 `select_asr_bias_terms` / `extract_context_entities`（默认 30 条、上限 40 条），从 `voice-vocabulary.json` 筛选人工/自学习高置信词并动态抽取非密码框屏幕上下文实体（窗口标题、选区、引号专名与大写技术标识符，遇 `is_secure_field` 强制清空）；`LocalVoiceRequest.{h,mm}` 新增 `enableTextStreamBiasing` 与 `contextSnapshotJSON` 由 `InputController.mm` 按非密码框场景开启；`textstream_worker.py` 改为换行分隔注入 `Qwen3-ASR-1.7B` 上下文防相邻英文实体粘连，并引入 `is_prompt_echo_hallucination` 在流式预览与分段提交阶段精准拦截多热词无连接词复述列表及 `<320 ms` 瞬态底噪吐词。
  2. **流式双态预览实时规整**：`VoicePipelineHelper.{h,mm}` 新增 `MSIMEVoiceFormatStreamingPreview`，由 `InputController.mm` 在 `partialStateHandler` 对 `finalized` 与 `draft` 分别执行 `mode=dictation`、`trailing_period_policy=keep` 的无网络确定性清洗与显式词表纠正（保留草稿前导连接空格），使悬浮窗实时 previews 与终稿呈现一致。
  3. **声调优先消歧与纯净提示**：为 `pinyin` crate 启用 `with_tone_num_end`；`hotwords::correct` 对同长度竞争候选按「已有精确词形 → 声调匹配字数 → 精确无模糊音节数 → 词表顺序」择优（保留常用词与跨常用双字词边界保护）；`vocabulary::select_prompt_terms` 为模糊拼音匹配附加 `+18/字` 声调重合度加分而不在 `<vocabulary>` 注入拼音后缀。
  4. **单字汉字扩词学习与常用词防别名毒化**：`extract_edit_corrections` 支持 1 字同音/近音汉字改写按常用词与停用动词边界外扩为 `2..=4` 字完整短词（拦住「的/得」等语法粒子）；`learn_corrections_in_preferences_dir` 与 `apply_alias_and_casing_rules` 禁止把命中 `common_words.txt` 的常用汉字词写入或执行盲替换 `aliases`（仅保留规范词作 ASR/LLM 偏置）；`VoiceEditTracker.mm` 读取聚焦文本框前同步调用 `MSIMEWakeAXAccessibilityIfSupported` 按需唤醒惰性无障碍树。
- **兼容跨卷符号链接工作区的 LaunchServices 构建产物注销**：`shurufa_installation.py` 注销构建产物时优先按 LaunchServices 原始登记路径（含符号链接前缀）执行 `lsregister -u`，若遇到跨卷符号链接或重链半成品触发 `-10814` 残留，则在 `try/finally` 内暂隐目录触发 `-gc` 清除悬空条目并复原目录。
- **语音上屏激活 IMK 权威信号并支持惰性 AX 动态唤醒**：修复 `T3 Code (Beta)`、`Telegram`、`DeepSeek Harness` 等应用在光标位于输入框内时被 `VoiceTargetEditability` 误判为「当前位置不可输入」并退回剪贴板的问题。此前虽已读取 `[client selectedRange]` 却在分类函数里未消费，也未探测 `[client attributesForCharacterIndex:0 lineHeightRectangle:]`，且 Electron/Chromium 冷启动惰性唤醒依赖 16 个硬编码 bundleID 白名单，导致冷态返回 `kAXErrorNoValue (-25212)` 即被拒。现在 `MSIMEWakeAXAccessibilityIfSupported` 动态探测可写的 `AXManualAccessibility` 与 `AXEnhancedUserInterface` 完成按需唤醒；当焦点 AX 元素暂缺或首次唤醒首帧呈 `AXWindow`/`AXApplication` 时，只要活跃 `IMKTextInput` 客户端给出有效选区或光标矩形即放行为 `Unknown` 交由 IMK 直接上屏，而浏览器只读 `AXWebArea` 等显式非输入角色依然严格拦截防吞字；同步删除 `VoicePipelineHelper.mm` 中重复维护的 173 行应用分类表，新增 `msime_client_voice_classify_app` 将场景分类收敛到 Rust 单一事实源。
- **语音个人词表隔离打字词典同音覆盖并引入常用词边界守门**：修复 `TextStream` + 润色链路下「直接」反复被篡改替换成冷门词「知界」的同音污染。根因在于 librime 单次分段选词写入 `made_words.json` 与 `msime_user.db` 的低置信词条在 Pre-LLM 阶段直接触发了无语境确定性拼音硬替换，再以已被污染的文本和居首词条去诱导大模型。现在 `rime_words` 仅导出 `made.count >= 2` 的词条；`vocabulary.rs` 为打字词库与快捷短语统一标注 `source = "dictionary"`，仅作为 `<vocabulary>` 提示词供 LLM 参考而退出确定性拼音硬替换；`hotwords::correct` 嵌入万象基础词库 `common_words.txt`（9,963 条 2–4 字高频现代汉语常用词），在同音匹配时保护常用词本身及相邻常用词边界不被腰斩；`InputController.mm` 与 `VoicePolishClient` 将无词表原文送入大模型润色，显式词表与别名兜底延后到润色后清洗（`msime_client_voice_polish_clean`）及失败降级分支。
- **语境首选要明显领先才换，并记住你的纠正**（维护者决定）。候选「前文之后以它开头」的对数概率要比 librime 原首选高出 2（约 7.4 倍）才换到第一位；此前谁高换谁，「……让我顺利的去」后打 `dachu`，模型只觉得「答出」比「打出」可能 1.1 倍也换了。逐词键入 9,530 个自然文本词，把原本正确的首选换错的次数从 155 降到 38，首选命中从 90.9% 略降到 90.1%。另外，语境首选换上来的候选被明确改选（数字键、点选、移高亮后空格）之后，同一串拼音下不再把它提到第一位，记在 librime 用户目录的 `context_rejections.json`；librime 自己的排序与学习不受影响。
- **语境首选不再把常用词换成生僻的同音词**。带前文打字时，「这个方案的」后打 `wenti` 首选成了「文体」，「他提出」后打 `le` 成了「乐」。原因是排名把前文和候选各自切成词元再连乘，而「的问题」「没有」这类常用搭配在模型的词表里本身是一个词元，分开算时越常用的写法越吃亏。现在比较的是「前文之后的文字以这个候选开头」的概率：允许一个词元从前文尾部跨到候选上，以候选开头的更长词元也算在它上面。逐词键入 9,530 个自然文本词，首选命中从 86.7% 升到 90.9%，把原本正确的首选换错的次数从 403 降到 155（关掉语境首选是 71.9%）。多字候选的排名只算到分出高下为止，最后一个按键上的排名第 95 百分位约 7 ms。
- 新增逐词键入的带上文评测集 `resources/eval/context-words-ud-v1.tsv`（取自 UD_Chinese-GSDSimp，CC BY-SA 4.0）和评测脚本 `scripts/eval_context_first.py`；装包检查用 `resources/eval/context-rank-v1.tsv` 的 20 条合成用例核对包里的排名进程。
- 仍会换错的是模型自己拿不准的地方（逗号后的「在」与「再」、「的」「地」「得」、领先幅度很小的同音词），以及用户改选过之后在相近前文里再次被换回去；这两处由同一天后面的门槛与纠正记忆处理。

## 2026-12-02

- librime 全拼在首屏显示前用本机 Chime 模型根据光标前文选择同音词。第 1 项、数字 `1` 与默认空格对齐；已经展示的候选保持原位。独立的模型整句行继续提供额外写法。

## 2026-12-01

- librime 全拼候选窗增加独立的「模型建议」行。随包 Chime 模型在本机生成整句，支持点选和方向键移入后确认。原候选的数字键和默认空格继续按原位生效。

## 2026-11-30

- **librime 路径上造出来的词进语音热词**：换核后新学的词在 librime 的用户词典里，语音聚合热词时读不到。现在分段选出来再上屏的词（两到七个字）记进 `made_words.json`，`msime_client_voice_vocabulary` 把它们和原词库的用户词一起聚合；从候选里删词时一并移除。语音一侧遇到没有分隔的拼音字母串时，按各字的读音切成音节（「银行」键入 `yinhang` 得 `yin hang`，不再取「行」的第一个读音）。librime 一次猜对的新词无法与常用词区分，不记。
- **librime 路径上组字中途的大写字母**：此前组字里来一个大写字母会把高亮的中文候选连同它一起上屏（`git` + `H` 上屏「个itH」，`mac` + `O` 上屏「马刺O」）。现在组字还只是一串小写字母时，整串连同大写字母交回原有内核继续组字，`macOS`、`iPhone`、`gitHub` 和开关关着时一样原样上屏；已确认过一段词之后的大写字母仍按原来的方式处理。
- **librime 路径上的英文单词补全**：词典、取词条件和位置规则与原有内核相同（经新的 `msime_engine::english_words` 共用）——满 5 个字母给前缀补全，首页至多 3 条，从第 2 位起；输入拆不成完整拼音音节、又正好是个英文词时它占第 1 位并成为空格上屏的默认候选；3–4 个字母且拆不成音节时给「精确匹配 + 2 条」；其余短输入只给精确匹配。英文行是显示序列里的附加行，librime 的中文候选顺序不动，不进学习。同一批输入在两条内核路径上第一页的英文行逐条相同，由测试对照。选词位置统计在 librime 路径上改按显示位置计（此前按 librime 下标，前面插了行时会偏）。
- **方括号改为以词定字，不再翻页**（维护者决定）：Shurufa 版的输入策略此前关闭以词定字、让 `[` `]` 与 `-` `=` 都翻页。现在候选窗显示时 `[` 上屏高亮候选的首字、`]` 上屏末字并结束组字；翻页用 `-` `=`、方向键和滚轮。策略在 `apply_shurufa_input_policy` 与宿主的固定取值两处同步，原有内核和 librime 两条路径都生效。
- **librime 路径上的内联 Emoji**：沿用原有的摆放规则（`slot_allocator`）与偏好表——前两条候选里有精选表里的词并且它盖住整段输入时，主推 Emoji 投影在第 3 位，同词备选放第 2 页开头，选过的备选下次成为主推；永不占第 1 位，固定排位优先，字形筛选里和光标不在末尾时不投影。为此候选呈现统一成一条显示序列：翻页、移动高亮、数字选词与展开网格在字形筛选、固定排位和 Emoji 三种情形下走同一套位置计算；展开网格的顺序现在与候选窗一致（此前有固定排位时不一致），Home 键在有固定排位时也恢复「已在第一格则移到组字开头」。
- **librime 开关不再影响双拼**：librime 的方案只有全拼，此前开关打开后双拼会话的小写字母也被交给它。现在只有全拼会话把拼音交给 librime，双拼照旧由原有内核处理。
- **librime 路径上恢复小写 `v` 快捷工具**：此前空闲时的小写字母一律交给 librime，`v1+2*3`、`v123`、`v2026.11.4` 这类输入在开关打开后失效（`v` 进了拼音组字，数字被吞，运算符把 `v` 上屏）。现在空闲时的小写 `v` 照旧进入原会话的计算与数字入口；`v` 后紧接小写字母时取消入口，把两个字母一起交给 librime。
- **librime 路径上的以词定字**：`msime_client_select_edge` 取候选的首个或末个汉字，连同先前已确认的字一起上屏并结束组字；不经 librime 的选择与学习，候选顺序不变；候选里没有汉字时不处理。Shurufa 版的输入策略把以词定字关着，宿主不会触发它，这一条只是让接口在两条路径上语义一致。
- **librime 路径上的固定排位与置顶**：候选可以固定在某段拼音的第 1–5 位（置顶即第 1 位），存在 librime 用户目录的 `fixed_positions.json`。会话层只在显示时把固定的候选放到指定的格子，候选身份仍是 librime 的绝对下标，翻页、移动高亮与数字选词按显示序列进行，固定在第 1 位的候选是空格上屏的那一条；librime 的排序与学习不受影响。
- **原有内核的导入词迁到 librime**：方案挂上可选的静态词库包 `shurufa_user`（`translator/packs`），`scripts/migrate_rime_user_pack.py` 把原用户词库里批量导入、万象词库没有的词生成为用户目录下的 `shurufa_user.dict.yaml`，librime 启动时编译挂载。本机 66,657 条导入词里 36,953 条万象已有、38 条读音对不上，写入 29,666 条；用它们原来的拼音键入，候选里找得到的占 0.997、首选 0.946，既有句子集的结果不变。逐条学到的词和调频记录按决定不迁移。
- **librime 路径上的 Tab 字形筛选**：组字且光标在末尾时按 `Tab` 进入筛选，之后的小写字母是筛选码，候选只留第一个字合码的（笔顺前缀或部件），码接在预编辑的拼音后面、不进组字原文；筛不出候选的字母不收，大写字母与 `Tab` 被吞掉，退格先删码、删光后再按一次退出，方向键先退出再照常处理；空格上屏筛出的高亮项，翻页、移动高亮和数字选词都在筛过的序列上。先选过一段词之后按 `Tab` 同样进入筛选（最初报告的「Tab 变翻页」）。匹配规则经新的 `msime_engine::glyph_filter` 与原会话共用同一份笔画词库和部件表。
- **librime 内核可在装机产物里试用（默认关闭）**：`build-shurufa.sh` 把 librime 1.17.0、语法模型插件 octagram、自有方案和万象词库的预编译结果装进 `Shurufa.app`（`Contents/Frameworks/librime.1.dylib`、`Contents/Frameworks/rime-plugins/`、`Contents/Resources/Rime/`），签名后用包内载荷和空用户目录跑冒烟用例。宿主读 `NSUserDefaults` 的 `ShurufaRimeCore`：`defaults write dev.shurufa.inputmethod.Shurufa ShurufaRimeCore -bool YES` 后重启输入法，拼音组字改由 librime 负责；缺省关闭，行为不变。建会话前在状态目录的 `rime/` 下准备用户目录并链接已安装的万象语法模型；这条路径上不拉起神经服务。librime 起不来时会话退回原有内核并记诊断，`Rime::create_session` 拒绝没有部署的方案（librime 自己会给出一个什么键都不处理的空会话）。新增 librime、其第三方库、octagram 插件（GPL-3.0）与万象词库（CC BY 4.0）的许可证声明。
- **librime 视图与原会话对齐**：`reading`、`display_reading` 留空（宿主见到 `reading` 非空会把它当作组字文本），音节边界照旧显示为 `'`，组字期间 `spelling_symbols` 为空、分隔符经标点入口进入组字；新增两个内核的视图逐字段对照测试。
- **`host-api` 的 librime 会话路径（开关默认关，装机产物未启用）**：`msime_client_create` 的选项带 `rime` 对象时，拼音组字交给 librime，其余入口不变；宿主目前不发送该键。同一时刻只有一方持有组字：原会话处在临时英文等自己的模式里时动作归它，librime 组字时归 librime（标点先结束组字、再按原有标点设置给出标点），两边空闲时只有小写字母交给 librime。视图统一经 `HostSession::view()` 返回，页码按宿主页大小从 librime 的高亮下标推导，这条路径不发神经请求。`Runtime::punctuation_after_external_commit` 提供不开本地模式的标点翻译。`crates/host-api/src/rime_tests.rs` 的 11 条操作序列测试在 JSON 与零拷贝入口上核对默认上屏与轮询时机无关、明确改选被记住、过期候选身份被拒绝、部分选词、翻页、标点结束组字、编辑命令与失焦、临时英文归属、数字选词。
- **完整门禁固定临时目录（`scripts/verify-local.sh`）**：`TMPDIR` 一律设为 `/private/tmp`，与 `eval-tier1.sh` 一致。此前只在路径超过 60 字节时才改，macOS 默认的 `/var/folders/…/T/`（49 字节）下引擎单测 `selecting_a_temporary_english_candidate_does_not_clone_full_ranking_rows` 的分配次数是 69、超过上限 67，完整门禁在未手动设置 `TMPDIR` 时必然失败。

## 2026-11-29

- **诊断与换核提案（`.agents/notes/proposed/architecture/2026-11-29-librime-input-core.md`）**：逐条复现 11-27 至 11-28 报告的现象并与分叉点引擎对照，确认问题来自评分没有共同刻度、首选随神经回包时序变化、学习与呈现脱节、删除再恢复时丢失跨层约定，以及验收范围覆盖不到这些行为；提出把组字、候选、选择、提交和学习交给 librime，项目只保留同步的会话映射、原生宿主和语音。现有内核保持默认，切换需单独确认。
- **`crates/rime-core`（未接入产品）**：经 librime 1.17.0 官方函数表的最小安全封装，运行时 `dlopen`，不保存候选状态，候选按当前片段里的绝对下标读取、高亮、选择与删除。`scripts/prepare_rime.py` 按 `resources/rime.lock.json` 下载、校验并预编译到 `target/rime/`；11 条契约测试在真实 librime 上核对默认候选确定、候选窗口是同一序列的切片、空格上屏高亮项、移动高亮后上屏新高亮项、明确改选被学习、默认接受不改顺序、部分选词留在组字里、回车与取消与退格、手动分隔符、删除学到的词条后恢复默认、进程内只启动一次。
- **自有 librime 方案 `resources/rime/shurufa.schema.yaml`**：只用 librime 内置组件加语法模型插件 octagram，不装载 Lua；词库取自万象拼音 v18.1.14，拼写运算只保留去声调与简拼，不含错拼容忍派生。`crates/rime-core/examples/eval.rs` 在既有评测集上度量：词级 25119 条首选 0.715、前五 0.912，`sentences-v1` 0.867，`sentences-neutral-v1` 0.769，`shurufa-spoken-v1` 0.758；每条键入两遍，首选不一致 0 条。`scripts/test-rime-resources.py` 核对锁文件与「方案不引用脚本组件」。

## 2026-11-27

- **双音节词库缺失复合词 `3×3` 入池保底、低频词典壁垒连续退让与惊奇度去噪（`lattice/decode.rs`、`quanpin/dictionary.rs`、`neural_v2.rs`、`input-runtime/src/runtime.rs`、`ShurufaNeuralEngine.cpp`、`shurufa-tier1-guardrails-v1.tsv`）**：
  - **双音节 `3×3` 常用单字网格保底与跨切分防截断**：将词网格首尾单字多样性配额扩至 `n == 2`，将双音节拆分池扩至 `12` 席（前 `4` 路上下文高分拆字 + `top3(c1) × top3(c2)` 常用单字网格）并前置排入 `MAX_GENERATED_SENTENCES = 16` 窗口，同时在 `merge_alternative_sentences_at` 跨隔音切分重排（如 `yu'an'kong`）时保持 `3×3` 首尾多样性并在 `Runtime::take_neural_request` 同步对齐缺 `g` 尾音纠错（`-1.85 nats`）尾槽保底，利用因果语言模型同首字前缀树零额外 `llama_decode` 成本让 `远控`/`拉群`/`拉流` 等词库缺失复合词 100% 进 Stage A。
  - **双音节孤立低频词典壁垒按真实词频连续退让 + Stage B 惊奇度剥离错拼项**：`neural_v2.rs` 对完整全拼双音节按已测频词典最高 `stat_log_prob` 在 `[-11.8, -8.8]` 区间平滑缩放非成词拆字保护（同时保留词典桶 `0.0` 相对基准以抵御错拼劫持，且 3+ 字成语与简拼/混拼维持 `1.0` 完整成词保护）；`ShurufaNeuralEngine.cpp` 统计 `best_avg_char_lp` 时排除错拼候选（如 `管控*`）并对带语境高惊奇双音节放行 1 步受限束搜索（救回 `稳帧` 等第 4 位以外同音字复合词）；`shurufa-tier1-guardrails-v1.tsv` 扩至 `215` 例（新增第 6 组 `oov-2char` 达 `100%` Top6，全套 `427` 例门禁零倒退、零违禁幻影）。

- **收敛 `stat_log_prob` 重复计分并消除翻页扩容覆写已落定神经排序（`session/candidates.rs`、`neural_v2.rs`、`input-runtime/src/runtime.rs`、`tier1_eval.rs`）**：
  - 修复 `Runtime::expand_cached_candidates` 在用户翻页或展开全量候选（`all_candidates()`）时用未重排快照覆盖已落定的 Tier 1 `Qwen3-0.6B` 排序与 `InjectedBeam` 束注入项的问题：按 `neural_settled_epoch` 无损保留前排已落定顺序并重绑扩容后最新 `EngineRow` 下标（`417` 例端到端评测 `expand_wiped` 彻底归 `0` 并升级为硬门禁）。
  - 消除 `Session::neural_v2_metadata` 对词典候选同时向 `stat_log_prob` 与 `collocation_log_prob` 重复累加 `.gram` 搭配分的耦合，同时补齐空上文下 `3+` 字词典短语与合成整句对称的词内尾字 `.gram` 衔接并将成词掩码扩至 `2..=5` 字（`spoken-v1` Tier 1 `Top1/Top6` 进一步升至 `91.7% / 98.3%`、零倒退）。

- **主词库只读校准边车与离线权重重标定管线（`dictionary/calibration.rs`、`dictionary/pinyin.rs`、`lattice/octagram.rs`、`build_lexicon_calibration.rs`、`build-shurufa.sh`、`stage-resources.sh`）**：
  - 新增 `SLXC` v1 只读二进制校准表 `shurufa-lexicon-calibration.bin`（随包置于 `Contents/Resources/language-dictionaries/`，构建期在整库 `70` 万+键值上校验零碰撞 `seed`），由 `PinyinDatabase::open_for_runtime` 在全拼/双拼读边界零分配挂载且自动退让已被用户学习改写的权重，保持 `msime-pinyin.db` 锁哈希与用户代次完全无侵入。
  - 从源头压制 `947` 条 `tbl_1_*` 单字零权方言/讹误幻影（保留 `weight == 1` 合法生僻多音字与 `n/ng -> 嗯`），将 `557` 条非词汇化高权「`X的`」伪词（如 `鱼的`/`雨的`/`到的`，保留 `28` 个已词汇化代词/评价词）降权至 `80`，并基于 `GramDb::exact_phrase_ln_count` 为 `20.8` 万条高频口语 `weight == 100` 短语平滑赋予对数线性权重（`yudedao` 首屏净化为 `#1 遇得到 / #2 欲得到 / #3 于得到 / #4 欲得 / #5 育德`，`spoken-v1` Tier 1 `Top6` 升至 `98.3%`）。

- **全拼两阶段投机纠错纪律、隔音偏移补偿与动宾离合词拆插恢复（`lattice/decode.rs`、`lattice/separable_vo.rs`、`quanpin/dictionary.rs`、`session/candidates.rs`、`neural_v2.rs`、`input-runtime/src/runtime.rs`）**：
  - **根治干净全拼首槽误纠劫持并守住真错字召回**：限制 2–5 音节合法全拼单句至多 1 条纠错边（杜绝 `gongxunyongji -> 通讯统计*` 双错字幻觉），对 3+ 音节含多字词合法字面路径禁止投机纠错在 Tier 0 篡夺首槽并在 `merge_alternative_sentences_by_score` 维持未纠错字面榜首，同时在 `Runtime::take_neural_request` 为被 `ordering.rs` 延后的首条整串纠错句保底 1 个尾槽入池席位供 `Qwen3-0.6B` 裁决（`sentences-v2` 四字句 Tier 0 误纠劫持由 `26.1%` 压至 `1.1%`，Tier 1 `Top1/Top6` 升至 `91.3% / 96.7%`，真错字控制组 `85.0%` 零回退）。
  - **隔音多拆边偏移红利补偿与动宾离合词拆插恢复**：挂载 `.gram` 时扣回多拆零声母备选句的边偏移红利并同步校准 `HIATUS_SPLIT_CHANNEL_PENALTY = -1.4`；在 v2 统一对数概率尺度上恢复 356 条零分配动宾离合词拆插补边与空上文单跨度合成词尾字 `.gram` 衔接（`spoken-v1` `separable-vo` 达 `100%` 首页召回，全集 Tier 1 `Top1/Top6` 升至 `90.8% / 97.5%`、零倒退）。

- **端侧两阶段（Tier 0 + `Qwen3-0.6B` Metal）自动化真实模型评测门禁（`tier1_eval.rs`、`shurufa-tier1-guardrails-v1.tsv`、`eval-tier1.sh`、`verify-local.sh`）**：
  - 新增 `crates/input-runtime/examples/tier1_eval.rs` 与 `scripts/eval-tier1.sh`，在单次热启动的真实 `ShurufaNeuralService`（`Qwen3-0.6B-Base-Q4_K_M.gguf`）+ 锁定 `msime-pinyin.db` + 万象 `.gram` 上以约 `14 s` 跑完 `417` 条端到端用例并接入 `scripts/verify-local.sh` 硬门禁；同步度量 Tier 0/1 `Top1`/`Top6`/`MRR`、干净句首槽误纠劫持率、Tier 1 净救回/倒退数、违禁幻影篡位数、`all_candidates()` 展开覆写数与 `p50`/`p90` 延迟。
  - 新增全合成护栏评测集 `resources/eval/shurufa-tier1-guardrails-v1.tsv`（205 例，含 24 核心单字 × 6 类左边界 144 例、古音幻影防篡位 14 例、`weight == 100` 占位整词 15 例、真错字召回控制组 20 例与中英混排语境 12 例）及 `scripts/test-tier1-eval-suite.py` 契约检查。

- **未测频占位整词词网格组合升格、单字幻影异读护栏与非汉字左边界 BPE Token Healing（`types.rs`、`lattice/merge.rs`、`lattice/octagram.rs`、`ordering.rs`、`session/candidates.rs`、`neural_v2.rs`、`input-runtime/src/runtime.rs`、`ShurufaNeuralEngine.cpp`）**：
  - **带上文 3–4 字未测频占位整词升格与 Tier 1 尾槽保底**：修复主词库 `238,926` 条 `weight == 100` 未测频占位整词（如「`怎么个事`」「`遇得到`」「`答案就是`」「`大爱无疆`」「`擦边主播`」「`有毛病吧`」「`按理来说`」「`干得漂亮`」「`恶狠狠地`」「`阿鼻地狱`」）在有中文上文与万象 `.gram` 时因后置护栏叠词网格去重而反被挤出首页与 `Qwen3-0.6B` 16 候选池的回归；`WordItem` 新增 `lattice_log_prob_milli_nats: Option<i64>` 保留 `CandidateSource::Database` 身份与可编辑性，`merge.rs` 仅在多词组合验证（`path.words.len() >= 2`）时升格入主块（继续后置未验证的「`先哲之石`」），`ordering.rs` 纳入主读法并修正同首 `leader_head_cap`，`candidates.rs` / `neural_v2.rs` 新增 `stat_from_lattice` 独立分桶归一，`runtime.rs` 在 3+ 音节满池时向 `candidates[4..]` 尾槽抢救至多 `2` 条后置精确词典整词（「`我看看` + `zenmegeshi`」Tier 0/1 双 `#1 怎么个事`，`yudedao` 稳居首页 `#2–#3 遇得到`）。
  - **单音节 `weight <= 1` 幻影异读护栏**：修复 `msime-pinyin.db` `tbl_1_*` 中 `552` 条高频字零权/极低权古音异读（如 `me -> 没(0)/末(0)`、`ti -> 是(0)`、`wei -> 有(0)`、`ne -> 那(0)/哪(1)`、`shui -> 说(1)`）被 `.gram` 与 `Qwen3-0.6B` 凭上下文反超现代常用字的问题（如「`青爷在说喊你开店` + `me`」原出 `1 没 / 2 么 / 3 末`）；当同音存在 `weight >= 100` 实证读音时，拦住 `weight <= 1` 单字参与 Tier 0 `.gram` 提权与 Tier 1 神经竞争并保留在后排可翻找（「`青爷在说喊你开店` + `me`」稳定 `#1 么`）。
  - **非汉字左边界 BPE Token Healing（空格/标点 + 汉字）**：修复 `ShurufaNeuralEngine.cpp` 此前仅对汉字末 token 做左边界 Token Healing 导致 Qwen3 词表 `78` 条 `" " + 汉字` 合并 token（如 `" 和"`、`" 的"`、`" 是"`、`" 在"`、`" 不"`）与 `5` 条 `"，" + 汉字` 合并 token 在英文接空格后被漏算并吃下 `-5~-8 nats` 伪影暴跌的问题（原「`turnitin ` + `he`」将「`和`」挤至第 2–3 页、`turnitin  + shi` 将「`是`」挤出首页）；补齐非汉字前导 token 索引、精确条件分母 `Z_last` 与单字愈合前缀和（`turnitin /ChatGPT /macOS ` 后接 `he`/`de`/`shi`/`zai` 全线 `#1`）。

## 2026-11-26

- **跨音节吞音恢复、免切换句内混输、`AppScope` 场景隔离与右边界句读闭合校准**：
  - **跨音节同辅音吞音恢复与 `*gn -> *n` 音系竞争（`pinyin/`、`quanpin/dictionary.rs`）**：引入 `geminate_boundary_syllable` 与三态 `GeminateCoda`（`-n+n-` / `-ng+g-` 吞音弧，`CHANNEL_GEMINATE_ELISION_PENALTY = 2.35`）及 `*gn -> *n` 动态音系候补（`2.95 nats`），严守 `autocorrect.rs` `correction_table` 静态行数（`807/4442/340/11939`）零改动；在 `merge_syllable_dag_competing_cuts` 中分离排序毫 nat 分与 `dict_weight`，恢复两音节降格吞音实词的正词典权重，做到 `chunuanhuakai -> 春暖花开`、`changjiangungun -> 长江滚滚`、`zhinengongju -> 智能工具`、`mohuyign -> 模糊音` 稳健召回且日常干净直拼零回归。
  - **开发者品牌英文规范词表叠加层与免切换句内同轨混输（`dictionary/english/`、`ime/code_switch.rs`、`ime/queries.rs`）**：新增编译期 `162` 条开发者/品牌标准大小写词表 `CANONICAL_TERMS` 叠加修复随包词库零权重/小写/缺失词（如 `ChatGPT`/`macOS`/`GitHub`/`DeepSeek`/`PyTorch`/`MLX`/`PR`）；在全拼整段不可完整拼读时启用 `CodeSwitchDecoder`（最多 `2` 个英文槽位、`O(n^2)` 全拼可达性、2 字母高置信白名单防误抢中文介词），支持 `woshiyongmacos -> 我使用macOS`、`woshiyongmacoshegithub -> 我使用macOS和GitHub`、`bangworeviewzhegepr -> 帮我review这个PR` 免切换同轨混输。
  - **前台应用 `AppScope` 场景隔离与 Rime `.dict.yaml` 自动识别（`session/`、`input-runtime/`、`host-api/`、`client-services/`、`platforms/macos/`）**：打通 `msime_client_set_app_bundle_id` → `InputSession::app_scope` 全链路分桶隔离与退格负反馈按桶回滚（仅内存映射 5 类粗粒度枚举且绝不落盘原始 `bundleIdentifier`，`syncFieldTraits` 先于 `syncAppScopeContextForClient:` 同步并在安全/隐私态强制复位 `"general"`）；为 `ImportFormat::for_text`、跨批导入通道与 macOS 词库窗口补齐 Rime `.dict.yaml` / `.yaml` / `.yml` 自动识别与格式保留。
  - **端侧右边界句读闭合校准与占位长词对称修复（`ShurufaNeuralEngine.cpp`、`merge.rs`、`neural_v2.rs`、`candidates.rs`）**：`ShurufaNeuralEngine` 无右文时在多字候选主树终点聚合 `，/。/？/！/\n` 五个闭合符对数概率（`kRightBoundaryClosureWeight = 0.80`、截断 `[-5.5, 0.0]`、单批预算不变且同步校准 Stage B）；`merge.rs` 去重命中未测频占位长词时保留原行并回填 `sentence_words`，`neural_v2.rs` 为榜首未测频占位长词恢复 `0.0` 相对静态先验，`candidates.rs` 共用 `sentence_tail_collocation_log_prob` 补齐占位长词句内末词 `.gram` 搭配衔接，消除无右文开放前缀虚高（`woshiyigebing` 在多类上文下稳定 `#1 我是一个兵`）。

- **多音节候选首词多样性、分段前缀直达与生僻字尾收敛**：
  - **词网格中间列防垄断与混淆网络 `[1, 1] -> [1, 1]` 联合重解码（`decode.rs`、`merge.rs`、`quanpin/dictionary.rs`）**：引入中间列按父假设单字出边上限 `PER_PARENT_DEST_CAP = 8`、`terminal_beam = 224`、末列 `[1, 1, ...]` 限流与 `MULTI_CHAR_HEAD_RESCUE_LIMIT = 3` 多字首词保底通道、`build_multi_head_seed_anchor` 首词种子锚点、算子 C2 相邻单字 `[1, 1] -> [1, 1]` 双向 `.gram` 联合重解码及多样性保护的前 6 上浮机制；3–4 字带汉字上文与 `.gram` 时后置 `weight == 100` 未测频占位词并修复 `has_exact_literal_dict_leader` 防止误纠行篡夺首位；实机「`还真是` + `xianzhezhishi`」在 Tier 0/Tier 1 首页同时呈献「`贤者之石`」与前缀「`闲着`/`贤者`」，`shurufa-spoken-v1.tsv` `immediate_top1 / top6` 达 `0.750 / 0.917`、`sentences-v2.tsv` 达 `0.599 / 0.837`。
  - **Tier 0/Tier 1 对齐 `4+2` (`2+1+1`) 首词多样性与第 2–4 页 `24` 席前缀直达（`ordering.rs`、`neural_v2.rs`、`host/session.rs`）**：传递排除隔音膨胀的 `lexical_head` / `has_lexical_head` 标记，统一由 `2+1+1` 3 遍选拔保障首页至少涵盖 2 种以上不同多字词首词读法，同时扩展 `MAX_RERANK_PATHS = 24` 与第 2–4 页 `24` 席前缀短词/常用单字（双音节精确词阈值收敛为 `4` 并在前 8 席后穿插 6 个常用单字）；单音节 `cand_cap = 24`（`ShurufaNeuralEngine.cpp` 同步）并上调 `NEURAL_PROVISIONAL_WINDOW` 至 `70 ms`（`MAX_FAST_SPACE_WAIT = 55 ms`）以避免热态 16 候选 Metal 推理提前锁槽 0。
  - **多音节尾部净化（`session/candidates.rs`）**：非 `Tab` 笔画筛选且非单字模式下，剔除多音节非主切分隔音单字与 `weight <= 0` 扩展区古汉字并收敛合成整句上限为 `16`（「`还真是` + `xianzhezhishi`」总页数由 `184` 页压至 `15` 页 / `89` 项）。

- **自造词学习闭环修复、轻量 `Tab` 笔画筛选恢复与第 1–5 位固定排位重构**：
  - **打通自造词与神经束候选学习闭环**：消除 `InputSession` 独立的第二条 `QuanpinEngine` 连接造成的双连接缓存脑裂，改为统一复用 `ProviderRegistry::quanpin_mut()` 并统一执行 `reset_all_caches()`；在自组/造词写库及 `InjectedBeam`（含 `Action::Command(Command::CommitCandidate)` 与分段前缀 `locked_prefix` 拼接）提交后同步记录 `personal_selection_events` 与 `last_overlay_learning`（保持 5 秒紧接退格回滚）；对静态首位 `< 500` 的弱先验键放开单次自造词即时首槽召回，不降低高频核心词 `1.8` 次防劫持门槛。
  - **在纯 macOS 统一流水线上恢复轻量 `Tab` 笔画与偏旁部件筛选**：基于 `scripts/fetch_stroke_dictionary.py` 随包内置 `msime-stroke.db`（`Contents/Resources/language-dictionaries/`）及引擎内置 `chaizi` 拆字表，恢复全拼/双拼 `Tab` 笔画（`h/s/p/n/z/d/x`）与部件首字母/全拼/俗称辅助筛选；激活筛选期间（`preedit` 含 `｜`）自动挂起 Tier 1 神经重排与内联 Emoji 投影，退出即恢复。
  - **重构并恢复第 1–5 位固定排位（与 L4 席位锁一致）**：贯穿 `WordItem`、`CandidateEntry`、`UnifiedScorer`、`SlotAllocator`、`PurePresenter`、`Runtime`、`host-api`（`msime_client_fix_candidate_position` / `msime_client_clear_candidate_position`）及 macOS 原生候选右键子菜单（`固定排位` → `第 1..5 位` 勾选态 + `取消固定`）；实现 `fixed_candidate_positions` 与 `pinned_candidates` 双向同步以防第 1 槽残影，统一槽位分配器让云候选、`CloudPending`、`AiSuggestion`、内联 Emoji 与神经注入候选绕行全部 L4 固定席位。

## 2026-11-25 — 11-26

- **纯 macOS 单产品减法与三段单向候选管线收敛**：
  - **物理减法收敛单产品**：物理移除 `windows / linux / android / ios / harmony` 五个平台目录、`apps/`、`packages/ui`、`plugins/`、`fuzz/`、多余 crates 与多 edition 契约（仅保留 8 个 Rust crate、`platforms/macos` 与 `ShurufaNeuralService`），移除非拼音方案、8 套辅助码表、`Tab` 笔画筛选、包内 4.5 MB / 25 MB 旧 `safetensors` 模型及 macOS 侧 Sparkle / Tauri / 云剪贴板 / 云词库 / 悬浮栏 / 屏幕键盘等死模块，收口 `scripts/run-checks.sh` 与 `scripts/verify-local.sh`；同步重写 `docs/ARCHITECTURE.md` 与 `AGENTS.md` 并归档架构决策笔记。
  - **三段单向纯管线与双边界神经算子**：围绕不可变 `CursorSnapshot`（含左右上下文与段内暂存前缀 `locked_prefix`）建立 `RecallPool<CandidateEntry> → UnifiedScorer → PurePresenter` 唯一单向管线，废除平行数组快照、`IndexRemap`、`usize::MAX` 假下标及多段原地洗牌；`ShurufaNeuralEngine` 收口为统一双边界条件对数概率算子（左 Token Healing + 右单字前缀边际化 + 句中右侧前瞻），候选右键菜单精简为「置顶到第 1 位」与「删除/屏蔽词条」。
  - **纯 Rust 托管 UDS 客户端与 `Provisional → Presented` 状态机**：将 `ShurufaNeuralService` 子进程生命周期、私有 UDS 二进制帧通信、`50 ms` 空闲预热、热态快敲空格有界等待及 `~28 ms` 微窗口延迟绘制与已绘出面板槽 0 硬锁全部下沉至 `crates/input-runtime`，物理删除 ObjC++ `ShurufaNeuralClient`，并修复候选窗已显示上一代时在 `~28 ms` `Provisional` 窗内按空格被旧面板身份栅栏吞键失灵的问题。
  - **单一 `config.json` 与零拷贝 `ShurufaViewSnapshot`**：废除历史 `NSUserDefaults + options.json` 双存储合并监听，收敛至单一 `~/Library/Application Support/Shurufa/config.json`（兼容首次幂等迁移既有配置）；按键与翻页热路径改用只读零拷贝结构体 `ShurufaViewSnapshot`，消除宿主侧 `_adaptiveCandidates` 影子分页状态。

## 2026-11-24 — 11-25

- **Shurufa v2 统一概率词格与端侧 Metal 两阶段神经解码架构**：
  - **Tier 0 统一真概率词格与混淆网络**：废除 `decode.rs` 的 `+47.63 nat` 人工断崖并清空 `separable_vo.rs` 原 356 条静态动宾硬编码表；自适应束宽（`56/40/32`）+ 零分配 `.gram` 查表 + 1-Span 混淆网络位置扰动消除候选后缀塌缩；3+ 字整句首屏调整为 `4+2` 读法布局。
  - **前端切分、简拼与物理错拼信道**：落地任意句长 A* 零声母隔音切分、长句边界词法剪枝、简全混拼与 4+ 音节纯简拼统一词网格解码、高频简拼与整串纠错概率竞争，以及统一 QWERTY 邻键/换位/缺后鼻音 `g`/两字母非法尾恢复信道。
  - **进程外 Metal 两阶段端侧神经解码（Tier 1）**：新增独立助手进程 `ShurufaNeuralService` 与 `libshurufa_neural.dylib`（私有 UDS 隔离显存，崩溃零掉键自动回退 Tier 0 并指数退避自愈，10 分钟空闲或内存压力自动卸载），默认自动发现本地 `Qwen3-0.6B-Base-Q4_K_M.gguf`（378 MB）；支持 512 字完整上文 KV-Cache 增量预热、Top-16 前缀树共享 KV 批量打分与惊奇度门控局部受限束搜索；纯 Rust `neural_v2.rs` 执行 3 参数线性融合与双兜底 80 ms 槽 0 锁（22 ms 延迟绘制窗，启用时关闭旧 25 MB 停顿精排）。
  - **防劫持个人学习与候选回归修复**：修复内联 Emoji 刷新吞词、非连续同音学习截断与双字 `1+1` 拼凑次选占位；单字键未置顶永不劫持第 1 槽、放开单字语境同音消歧并接入 `.gram` 跨界搭配；新增 5 秒内退格删光回滚 + 24 小时半衰期负反馈与有界 `[-1.5, +1.5]` nats 个人融合先验。

## 2026-11-20 — 11-23

- **全链路本地语音工程升级**：
  - 音频前端合并为单次重采样，新增 80 Hz 高通滤波、噪声门控温和 AGC、软限幅与纯静音误触判定；TextStream 升级全程 Silero VAD 状态机、256 ms preroll、18s/1200ms 软切段与按内存分级的空闲回收/内存压力释放，录音浮层区分「已定稿 / 实时草稿」双态预览。
  - Rust 共享层落地确定性后处理引擎（保缩进规整、块边界结巴与语气词/静音幻觉拦截、口述杠/横杠/斜杠/下划线/点合并、保守 ITN、中英盘古之白、技术词大小写纠正、跨语种个人词表 Top-K 筛选）、`<think>` 剥离与防幻觉清洗、OpenAI 兼容请求/SSE 解析（自动补全 `/chat/completions`）。
  - 新增本机托管 `llama-server`（仅监听 `127.0.0.1`、内存随机 API Key、录音开始异步预热、KV cache 固定前缀）与 `Ollama` 免 Token 本地润色闭环，新增 7.5 秒慢响应提示，支持选中文字口头改写，密码框实施分层隐私闸门。
  - 深化上下文感知：支持光标前后双向上下文读取、为 Chrome/Electron 安全激活 `AXEnhancedUserInterface`、在后台串行队列异步抓取焦点窗口可见屏幕文本（≤220 ms 预算，腾讯文档 `docs.qq.com/doc/` & `/sheet/` 纳入防卡黑名单）。
  - 落地 15 秒事后改错自动学词闭环：精准词边界差分提取、原子持久化 `voice-vocabulary.json`、屏幕右上角不抢焦点的毛玻璃学习气泡（带一键「撤销」与悬停暂停）、以及原生语音设置页「个人语音词表」增删管理卡片。
  - 补齐 IMK `KeyDown` 左右修饰键侧别判定，避免左 Option 误触右 Option 语音快捷键；将开始/结束提示音替换为干脆的 300ms 镜像双音；扩展 `voice_eval` 支持 TextStream 与润色评测。
  - 强化语音健壮性与防丢字闭环：起录首选麦不可用时自动回退至存活系统默认麦；录音中途监听 `AVAudioEngine` 配置变更、CoreAudio 默认/设备列表变化与采集卡死看门狗，支持跨采样率/声道数无缝重建重采样器并继续同一条录音与存档，彻底失麦时抢救已录语音；上屏前校验前台应用与 AX 聚焦元素可编辑性，焦点落到不可输入区域时绝不静默丢字而是复制并弹出不抢焦点的毛玻璃「结果已保留 · 一键复制」预览卡片；识别失败或超时且已留存音频时弹出「重试识别 / 听写历史」恢复卡片支持从加密存档原地重跑；上一条处理中再按快捷键给出「按 Esc 可取消」提示；`ctrl_v` 临时粘贴自动备份并在 220 ms 后无损恢复用户原剪贴板。
- **候选词决策链五层重构**：
  - Stage 0：补齐分阶段归因评测、停顿翻转统计与口语基准集。
  - Stage 1：落地纯函数 `SlotAllocator` 与重排后 4400+ 精选内联 Emoji 投影（带 MRU）。
  - Stage 2：修复万象语法搭配分数的 `LOG10_E` 错误衰减。
  - Stage 3：单趟复用逐键键盘神经分数、停顿精排锁定稳定榜首并标定语境同音词。
  - Stage 4：落地独立个人学习叠加层、30 天半衰期贝叶斯排序与紧接退格即时回滚。

## 2026-11-17 — 11-19

- 接入万象 LTS 语法搭配模型（`wanxiang-lts-zh-hans.gram`）：`install-shurufa.sh` 首次安装缺包时自动拉取并默认启用，设置页新增「万象语法搭配」开关。
- 组字开始前读取一次光标前的现成文本（支持 `IMKTextInput` 与已授权辅助功能的应用；空闲不弹窗，密码框和终端不读），剥离非汉字前缀后送入词格、万象语法窗口和神经重排，并按上文重排多字同音词。
- 中文组字补上离线英文单词前缀与大写起手自动补全（3～4 字母不可拆前缀、5 字母以上前缀、`Shift+字母` 起手，回车原样上屏），不设内部英文模式、Caps Lock 交给系统切 ABC 的边界不变。
- TextStream 本地流式语音模型升级为 `Qwen/Qwen3-ASR-1.7B`。
- 无权重导词（含 `.scel` 细胞词库、纯汉字词表等）与全拼自造词按同音键既有最高词频动态标定初始权重，不再固定 `10000` 空降压过低频固有词；离线词库构建器支持混入口语 N 元语料。
- 整句与调频收敛：补齐动宾离合词（如「许个愿」「请个假」）拆插解码；收紧全拼整句纠错门槛与重排席位，去掉候选窗重复的纠错原始按键回显；为短串神经重排引入静态先验赤字护栏与首选防抖阈值；为超高频核心词自动调频建立渐进护城河（防单次误选击穿，且不阻断强上文同音纠偏）。

## 2026-11-12 — 11-16

- 修复 Tab 偏旁与笔画筛选：进出或增删筛选码时回到第 1 页；支持常见部首俗称（如 `jiao` 绞丝、`dan` 单人）、偏旁全拼前缀、右/底部首与常用独体字；纯 `x` 只按部件筛，不再当全字库通配笔顺；收敛长句筛选时的次选整句。
- 开启本地神经排序时保留主切分的其余整句路径供翻页与停顿后精排使用；补齐指物代词「它」的对称短语与长句前缀多样性解码，优化次选整句排座。

## 2026-11-06 — 11-09

- 随包内置 25 MB 停顿后精排模型，设置页新增「停顿后精排」开关。
- 原生词库窗口支持导入搜狗细胞词库（`.scel`，含 `DCS` 和 `ECS` 布局），大词表改为整份分批导入。
- 候选右键菜单改用非激活面板绘制，不再抢走 Zen 等客户端的键盘焦点。
- 手动置顶的词不再被自动调频挤到第二位；置顶统一只记在引擎里，候选窗不再另按本机置顶表二次挪位。

## 2026-11-04

- 全拼、双拼打完拼音按 Tab，按第一个字的笔顺筛候选：`h` 横、`s` 竖、`p` 撇、`n` 或 `d` 点、`z` 折，`x` 代表任意一笔。也认部件的拼音首字母，比如口是 `k`、亻是 `r`、艹是 `c`。Backspace 逐个删掉筛选字母。包里因此带上了笔画词库，设置页有开关。
- 全拼里打小写 `v` 进入计算与数字：`v1+2*3` 出结果和算式，`v123` 出中文大小写数字和大写金额，`v2026.11.4` 出几种日期写法，`v3jin'g` 做单位换算。`v` 后面直接跟字母时和原来一样当拼音打。
- README 改写成个人 fork 的说明；删掉上游的 README 译文、贡献指南、行为准则、安全策略、issue/PR 模板、赞助配置、Dependabot、全部 GitHub Actions 工作流、隐私说明和代码签名策略。

## 2026-11-03

- 每次录音都写进本机的加密存档，设置页新增「听写历史」，可以设保留期限。密钥第一次录音时生成在登录钥匙串里，只在这台机器上有效。
- 录音期间的普通按键不再打断录音。
- 语音组合键在系统层吞掉时补上输入监控授权，设置页显示各项权限的状态。
- 补全词和前缀区间的候选不再当作已经打完的回答交给重排。
- 构建改用钥匙串里固定的本机自签名证书「Shurufa Local Signing」签名，重编重装后麦克风、辅助功能、输入监控的授权不用重新给。

## 2026-10-30 — 10-31

- 语音快捷键区分左右修饰键。
- 语音组合键在系统层吞掉，不再先触发前台应用里的快捷动作。
- 个人上下文重排不再让前缀候选压过整词。
- 安装后通知菜单栏重读输入源；构建时把源码修订写进 bundle；准备宿主失败时报出具体原因。

## 2026-10-29：收窄成「系统拼音 + 语音」

- 以 macOS 的输入源为唯一权威：不再自己切换中英文，英文交给系统 ABC，Caps Lock 交还系统。
- 只保留一个语音快捷键，去掉 Shift/Control 轻点、各种切换组合键和维护快捷键。
- 关掉快捷模式、临时英文、日期、Unicode、快捷短语、Emoji、颜文字、超级简拼、命令、提及、拆字、符号模式、混合候选、配对标点和智能标点，设置页里的对应入口一并移除。保留基本中文标点、简繁、全角。
- 方向键移动候选，数字和空格选词，中括号和减号、等号翻页，滚轮浏览，这些固定可用。
- 默认关掉辅助码，去掉候选窗上的中英状态标记。
- 语音默认只在浮层里预览实时文字；录音条改成一行。
- 整理：明确关闭整理时以它为准，补全整理接口地址，失败时提示已回退原文；不再把口述改写成列表。
- TextStream 不再把用户词库当作识别上下文。
- 切换输入源时，组字中的字母原样上屏。
- 安装：重装只登记新包、不再先停用输入源；刷新沙盒应用的输入源缓存；父输入源声明简体中文。

## 2026-10-28：Shurufa 成形

- 新增 `shurufa` 版本：独立的 bundle 标识、输入源和数据目录；自己的名字、图标和菜单图标，关于页不再指向上游。
- 新装默认关掉外围功能，强制关掉使用统计和云联想。
- 语音默认使用本地流式识别 TextStream（Qwen3-ASR + MLX），默认开启大模型整理，可以从整理服务拉取模型列表；可以从 OpenLess 一键导入整理配置。
- 可以录制语音快捷键，统一按住说话和切换两种触发方式；跨窗口录音时最终文本只投递一次，失败时有提示或落到剪贴板；语音上屏沿用引擎的简繁输出规则。
- 增加 Shurufa 的构建、安装和 bundle 审计脚本；安装后核实只有一个 Shurufa 服务，安装备份移出可卸载的数据目录。

## 2026-10-27

- 收入 TextStream 本地流式识别的工作进程，随包安装运行环境。
- 原生输入法 bundle 可以不带 Sparkle 构建。
