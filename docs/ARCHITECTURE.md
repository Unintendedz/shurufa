# Shurufa 架构与工程约束

这份文档说明纯 macOS 单产品重构后的 Shurufa 分层架构、各层职责边界，以及不可随意打破的不变量。改动代码前请先读这里；日常工作流、本机安装与提交约定见 [AGENTS.md](../AGENTS.md)。

## 分层架构

仓库严格按「谁拥有什么状态」分层，自上而下为：

```text
platforms/macos (Shurufa.app + 原生 AppKit 设置窗)   IMKit 事件捕获、候选面板绘制、AX 上下文与音频采集
        │   零拷贝只读 ShurufaViewSnapshot + C ABI (msime_client.h)
        ▼
crates/host-api                                       C ABI 边界、单一 config.json 与词库/语音管理入口
        │
        ▼
crates/input-runtime                                  会话编排、UDS 托管 ShurufaNeuralService、两阶段状态机
        │
        ├──▶ platforms/macos/src/neural               ShurufaNeuralService（进程外 Apple Metal Qwen3-0.6B 推理）
        ▼
crates/engine                                         纯 Rust 输入内核（CursorSnapshot → RecallPool → UnifiedScorer → PurePresenter）
```

各层具体职责如下：

- **`platforms/macos`**：macOS IMKit 原生宿主（`Shurufa.app`）与进程内原生 AppKit 设置窗口（`platforms/macos/src/settings/`）。宿主只负责接收 `IMKInputController` 键盘事件、读取系统辅助功能上下文与前台客户端 `bundleIdentifier`（安全输入或密码框强制传空串）、采集麦克风音频，并将 `ShurufaViewSnapshot` 渲染为候选面板；宿主不持有候选分页影子状态，不直接操作神经网络套接字或调度重排定时器。
- **`crates/host-api`**：统一 C ABI 边界（`crates/host-api/include/msime_client.h`），为按键、翻页与选词热路径暴露只读零拷贝结构体 `ShurufaViewSnapshot`（`shurufa_session_view`、`shurufa_session_poll_neural`、`shurufa_session_flush_provisional_neural`、`msime_client_set_app_bundle_id`）以及异步重绘唤醒回调注册（`TRAIT_SECURE`/`TRAIT_PRIVATE`/`set_private_session` 时 Rust 侧硬复位 `AppScope` 为 `general`，绝不落盘原始 `bundleIdentifier`），同时承接配置读写、个人词库管理（含 Rime `.dict.yaml` 跨批自动识别）与语音/AI 辅助接口。
- **`crates/input-runtime`**：纯 Rust 会话编排层。负责托管 `ShurufaNeuralService` 子进程生命周期与私有 UDS 二进制帧通信（`neural_client.rs`）、`50 ms` 空闲上文 prefill 防抖、前台应用粗粒度 `app_scope_key` 透传、独立定时器线程驱动的 `PresentationPhase::Provisional → PresentationPhase::Presented` 状态机（`~70 ms` 微窗口延迟绘制与面板绘出后槽 0 硬锁）、热态快敲空格有界等待（`55 ms`）、非游离候选 `128` 扫描窗 / 单音节 `24` 候选神经入池、翻页扩容（`expand_cached_candidates`）下的 `neural_settled_epoch` 前排顺序与 `InjectedBeam` 无损保持，以及按稳定 `CandidateId` 驱动候选分页和退格负反馈学习闭环。
- **`crates/engine`**：纯 Rust 输入算法内核，围绕不可变 `CursorSnapshot` 执行 `RecallPool → UnifiedScorer → PurePresenter` 三段单向函数式管线（`crates/engine/src/pipeline.rs`）：
  - **支持能力**：仅覆盖全拼与双拼、OpenCC 简繁转换、基本中文标点与全半角、全拼/双拼轻量 `Tab` 笔画与偏旁部件筛选（依托随包 `msime-stroke.db` 与内置 `chaizi` 表）、中文组字下的英文单词自动补全（`msime-english.db` + `canonical_terms` 编译期开发者品牌规范词表叠加层）与免切换句内中英同轨混输（`CodeSwitchDecoder`）、精选内联 Emoji 投影（`slot_allocator.rs` / `emoji_mru.rs`）、小写 `v` 数字与算式计算、第 1–5 位固定排位（`fixed_candidate_positions` 与 `pinned_candidates` 双向同步）、万象 `.gram` 语法搭配与前台应用粗粒度 `AppScope` 分桶个人学习闭环。
  - **三段单向流**：`RecallPool` 负责多源召回（含跨音节 `-n+n-`/`-ng+g-` 吞音恢复与 `*gn -> *n` 音系竞争、多音节生僻古汉字/非主切分单字收尾净化 `MAX_GENERATED_SENTENCES = 16` / 首音节常用单字上限 `64`）、未测频占位长词 `sentence_words` 回填与经多词组合验证后的 `lattice_log_prob_milli_nats` 原地升格（保留 `Database` 来源），以及 `lexical_head` 元数据采集；`UnifiedScorer` 持有唯一三参数对数线性目标函数（`neural_v2_metadata` 对占位长词与词网格整句统一按 `sentence_words.last()` 计算 `.gram` 尾词搭配分，并透传 `stat_from_lattice` 避免升格占位词混入已测频词典桶或误触发非成词拆字罚分；无神经回包时由 `ordering.rs` 配合 `.gram` 与 `PER_PARENT_DEST_CAP = 8` / 多锚点混淆网络及算子 C2 `[1, 1] -> [1, 1]` 执行 `4+2` 读法配额 + `2+1+1` 成词首词多样性排座，有回包时由 `neural_v2.rs` 融合 `Qwen3-0.6B` 双边界概率并保证榜首占位长词先验对称；`Tab` 笔画/部件筛选激活即 `preedit` 含 `｜` 期间暂停 Tier 1 神经重排与内联 Emoji 投影）；`PurePresenter` 作为无状态纯函数一次性完成第 1–5 位 L4 固定席位与置顶保护（云/AI 候选、次选让位及神经融合均围绕已锁席位绕行）、首页纠错限流、内联 Emoji 锚定、英文补全上限（最多 3 席）与单字排座，所有动作通过 64 位稳定 `CandidateId` 寻址。
- **平行支撑 crate**：
  - `crates/client-base`：文件锁、原子写入、OpenCC 简繁转换等离线基础能力；
  - `crates/client-core`：以单一 `~/Library/Application Support/Shurufa/config.json` 作为唯一配置真源（兼容首次从旧偏好幂等导入），以及固定资源清单校验；
  - `crates/client-services`：词库维护与导入导出服务（支持 `.scel` 解码与 Rime `.dict.yaml` YAML 头自动识别）；
  - `crates/client-providers`：本地/云端语音识别、AI 润色与按需模型包管理；
  - `crates/path-trust`：受限路径与符号链接安全校验。
  - `crates/rime-core`：librime 官方 C API 的最小安全封装。运行时用 `dlopen` 装载固定版本的 `librime.1.dylib`，每个方法都是一次同步调用；组字、候选、高亮、选择、提交与学习全部由 librime 负责，本层不保存候选状态，候选用当前片段里的绝对下标指代。配套的方案是 `resources/rime/shurufa.schema.yaml`：只用 librime 内置组件和语法模型插件 octagram，不装载脚本，词库取自万象拼音发行包。`scripts/prepare_rime.py` 按 `resources/rime.lock.json` 下载、校验并预编译到 `target/rime/`（`librime/`、`template/`）；契约测试（`cargo test -p shurufa-rime-core`）和评测示例（`cargo run --release -p shurufa-rime-core --example eval -- --set <评测集>`）每次从模板克隆一份全新的用户目录，没有准备时测试打印 `skipped:` 后通过。
  - **librime 会话路径（`crates/host-api/src/rime_typing.rs`，开关默认关）**：`msime_client_create` 的选项文档带 `rime` 对象时，会话的拼音组字交给 librime。宿主只在 `NSUserDefaults` 的 `ShurufaRimeCore` 为真、且 bundle 里的载荷齐全时发送这个键（`MSIMEBundleRimeOptions`），缺省不发送，产品行为不变。同一时刻只有一方持有组字（`HostSession::route`）：原会话处在自己的模式里（大写字母开头的临时英文、快捷短语等）时动作全部归它；librime 在组字时动作归 librime，其中标点先让 librime 结束组字、再由原会话的标点设置给出标点（`Runtime::punctuation_after_external_commit`），音节分隔符 `'` 留在组字里；两边都空闲时只有小写字母交给 librime。`dispatch_session_transition` 只替换「交给 runtime 派发」这一步，大写锁定改道、生命周期、统计、全角与中英文空格处理不变；返回宿主的视图统一取 `HostSession::view()`，页码由 librime 的高亮下标和宿主页大小推导，候选 `id.index` 是绝对序号，代次从 2^40 起以免与原会话相等；librime 会话本身不请求旧内核的神经重排。`crates/host-api/src/rime_tests.rs` 在 JSON 与零拷贝两套入口上跑操作序列：默认上屏与轮询、等待时机无关，明确改选被记住且过期身份被拒绝，部分选词留在 `phrase_prefix`，翻页与高亮按宿主页大小，标点结束组字，回车、取消、退格与失焦，临时英文归属，数字选词与结束组字。建会话前 `prepare_user_data` 建好用户目录（状态目录下的 `rime/`），并把已安装的万象语法模型资源包以符号链接放进去；librime 会话不建立旧内核的神经服务客户端。librime 起不来（载荷缺失、方案没有部署）时会话退回原有内核并经 `diagnostics::report` 记一条 `librime core not started`，不会因此打不了字；`Rime::create_session` 先核对方案确已部署，因为 librime 选用不存在的方案也报成功、得到的却是什么键都不处理的会话。视图字段与原会话的拼音视图逐项一致（`reading` 留空、音节边界显示为 `'`），由 `composition_view_matches_the_original_session` 守住。Tab 字形筛选在这条路径上是盖在 librime 候选上的一层过滤（`GlyphFilter`）：匹配规则经 `msime_engine::glyph_filter` 与原会话共用（`msime-stroke.db` 的笔顺前缀加 `local::chaizi` 的部件），开关和词库路径沿用 `EngineOptions::tab_stroke_filter` / `stroke_dictionary`；这里只记筛选码和它属于哪一段组字（原始输入与已确认的字变了就失效），候选身份仍是 librime 的绝对下标，高亮始终落在合码的候选上，所以空格上屏的就是筛出来的那一条，翻页、移动高亮和数字选词都在筛过的序列上进行，每次至多扫 4096 条候选。组字在末尾时视图的 `spelling_symbols` 带 Tab，包括先选过一段词之后。固定排位与置顶（`crates/host-api/src/rime_positions.rs`）存在 librime 用户目录的 `fixed_positions.json`（`{ 拼音: { 位置: 候选 } }`，按当前片段尚未确认的原始输入记，置顶即第 1 位），同样只是显示上的一层：在前 512 条候选里找到被固定的文本后放到指定的格子，其余按 librime 的顺序补位，头部之后显示位置与 librime 下标相同；组字变化后把 librime 的高亮移到显示序列的第 0 格，候选行带 `fixed_position`；字形筛选有码时不套用。以词定字（`Action::SelectEdge`）由会话层直接完成：取这条候选的首个或末个汉字，连同已确认的字上屏，然后清掉 librime 的组字；字是用户直接指定的，不经 librime 的选择与学习，候选里没有汉字时不处理、组字保留；Shurufa 版的输入策略（`apply_shurufa_input_policy` 与宿主的 `-wordCharacterOptions` / `-navigationEnabled:`）把以词定字固定在方括号上、翻页固定在减号/等号上，两条内核路径都是这样。空闲时的小写 `v` 不交给 librime，而是照旧进入原会话的计算与数字入口（`local_expression_lowercase_entry`，产品里的日期也从这里来；行内日期时间候选同样被输入策略关着，不在 librime 路径上恢复）；入口上紧接着来小写字母时不是算式而是拼音，`HostSession` 取消入口并把 `v` 连同这个字母交给 librime（`Route::PinyinAfterV`）。librime 的方案只有全拼：`HostSession::route` 只在 `EngineOptions::scheme` 是全拼时把空闲时的小写字母交给 librime，双拼会话的拼音照旧由原会话处理。候选的呈现统一经过「显示序列」（`rime_typing.rs` 的 `Display`）：开头一段可以与 librime 的顺序不同（字形筛选筛过、按固定排位排过、插了内联 Emoji），其后接 librime 的其余候选；翻页、移动高亮、数字选词和展开网格都按它进行。内联 Emoji 的摆放直接复用 `msime_engine::slot_allocator::allocate_slots`（主推落在第 3 位、永不占第 1 位、绕开固定排位、备选放第 2 页开头）和原会话的偏好表（`emoji_mru.json`）。Emoji 只锚在前两格里盖住整段输入的候选上：librime 的 C 接口只说得出高亮候选盖到哪里，所以组字每次变化后把高亮临时移到这两格上各读一次再移回（`RimeTyping::completes`），不靠字数猜。Emoji 行不是 librime 的候选——身份是 `1 << 32` 加序号，高亮由会话层记，上屏时连同已确认的字直接给出并清掉组字，不经 librime 的选择与学习，也不计入打字统计；删词、置顶、固定排位和以词定字对它不起作用，失焦收尾时不替用户上屏它。英文单词补全同样是显示序列里的附加行：取哪些词、哪一条领先由 `msime_engine::english_words` 给出，它和原会话的混排（`ime::queries` 的 `mixed`）用同一本词典、同一套条件——「输入拆不成完整拼音音节」按音节表判定（`is_complete_pinyin_input`），不看 librime 能不能靠简拼凑出候选。摆放顺序与原会话一致：librime 的候选里先插英文行（领先时占第 0 格，否则从第 1 格起连着放，不超过首页；librime 的列表很短时其余英文词接在末尾），再套固定排位，最后投影 Emoji（分配器认得英文行：英文居首时不投影，也不楔进英文块）。领先的英文词在组字变化后直接成为高亮，空格与宿主在焦点离开前的收尾（`MSIME_FINISH_ON_FOCUS_LOSS`）上屏它；直接失焦与中文组字一样丢弃。附加行的身份不是显示位置，所以选词位置统计改由 `RimeTyping::display_position` 给出。librime 的组字还只是一串小写字母时来了大写字母，说明在打带大写的英文：`HostSession` 丢掉 librime 的组字，把这串字母和大写字母在原会话里重打一遍（`Route::CapitalInLetters`），之后由原会话按带大小写的字母串处理，与「大写字母开头的输入归原会话」是同一条规则；已经确认过一段词、或在字形筛选里时不交回，仍是先上屏组字、字母接在后面。没有采用 Rime 自带的 `table_translator` 混英文：跨翻译器的先后靠 quality 数值比较，中文和英文的分数没有共同刻度。尚未在这条路径上实现的有句内中英同轨混输。个人语音词表（`voice-vocabulary.json`）只供语音链路使用，两条内核路径都不把它当打字候选；语音词表由 `msime_client_voice_vocabulary` 从原会话的用户词库、librime「造出来的词」（`crates/host-api/src/rime_words.rs`，存 `made_words.json`）和这份自定义词表聚合：其中 librime 上屏一段曾分段选词的文字时先记下它和键入字母，但仅当累计上屏 `count >= 2` 时才向语音侧导出。来自两处打字词库与快捷短语的词条在 `vocabulary.rs` 统一标为 `source = "dictionary"`，聚合时仍参与 Top-K `prompt_hints` 筛选（含声调重合度加分且始终仅传纯净规范词）以供 LLM 上下文参考，但彻底不进入 `apply_pinyin_hotwords` 的无语境确定性同音替换及本地 ASR 解码偏置；通过 `msime_client_voice_vocabulary` 的 `skip_user_dictionaries` 与脱敏 `context` 参数可筛选至多 30 条高置信自定义词与动态屏幕/上下文实体作为 `asr_bias_terms` 注入 `TextStream`（密码框硬清空，worker 以换行隔离并发拦截多热词复述幻觉）；既有显式自定义词表（`voice-vocabulary.json`）保留确定性拼音纠偏并按声调与精确音节择优，`hotwords::correct` 内置万象常用词表（`common_words.txt`）与双音节跨词边界守门，保护「直接」「一直结束」等高频常用词不被模糊同音词篡改，事后编辑学词同时支持单字同音扩词与常用词防别名毒化；键入字母无分隔时，`hotwords_from_entries` 按各字读音切分为一字一音节。决策见[以 librime 接管输入内核](../.agents/notes/proposed/architecture/2026-11-29-librime-input-core.md)、[语音词表防同音污染](../.agents/notes/implemented/bug-fix/2026-12-05-voice-vocabulary-homophone-guard.md)与[解码期多模态上下文热词偏置、声调感知消歧与扩词纠错学习](../.agents/notes/implemented/architecture/2026-12-05-voice-contextual-biasing-and-edit-learning.md)，现有内核仍是默认。
  - **用户词库包**：方案的 `translator/packs` 挂了可选的 `shurufa_user`，librime 用户目录里有 `shurufa_user.dict.yaml` 时在启动时编译并挂到主词库旁边，没有就不挂。`scripts/migrate_rime_user_pack.py` 从原用户词库（`msime_user.db` 的 `user_dictionary_operations`）生成它：只取按写入分钟聚簇判定为批量导入、且万象词库没有的新增词；词库包只能使用主词库已有的带调音节，所以按万象单字表把原来不带调的拼音逐字对回带调读音，对不上的跳过；权重一律为 1。脚本只打印条数，词条不进仓库。
  - **librime 载荷的装包**：`platforms/macos/build-shurufa.sh` 运行 `scripts/prepare_rime.py`，把 `librime.1.dylib` 与 `rime-plugins/librime-octagram.dylib`（各取 arm64 切片、单独签名）放进 `Contents/Frameworks`，把方案、词库和预编译结果放进 `Contents/Resources/Rime`（只读，语法模型不随包）。签名之后用 `crates/rime-core` 的 `eval` 示例以包里的动态库、只读数据和空的用户目录跑 `resources/eval/rime-smoke-v1.tsv`，本机装有语法模型时再跑 `rime-smoke-grammar-v1.tsv`（只有插件装载并读到模型才答得对），要求首选全部命中，然后再验一次签名确认没有写包。空用户目录首次启动只做一次约 0.2 秒的部署检查，不重建词表。许可证登记在 `resources/licenses/`（librime、其静态链接的第三方库、GPL-3.0 的 octagram 插件、CC BY 4.0 的万象词库）。
  - 依赖方向固定为 `client-base → client-core → client-services` 与 `client-core → client-providers`（`services` 与 `providers` 互不引用），`input-runtime` 只依赖 `client-core` 与 `engine`。
- **`platforms/macos/src/neural`（`ShurufaNeuralService`）**：随包分发的进程外 Apple Metal 守护进程，承载 `Qwen3-0.6B-Base` 推理与 `ShurufaNeuralEngine` 双边界条件对数概率算子（汉字与空格/标点非汉字全边界左 Token Healing 与精确分母 `Z_last` + 右单字前缀边际化 + 句中右侧前瞻 + 无右文多字候选 `，/。/？/！/\n` 右边界句读闭合校准）。

## 不能打破的架构不变量

1. **算法与排座唯一权威在 `crates/engine`**：组词、错拼惩罚、搭配打分与展示排座一律留在 `crates/engine`，禁止在 `crates/input-runtime` 或 Objective-C++ 宿主层复制组词规则、重建第二套候选列表或按显示数组下标回写状态。
2. **异步时序与槽 0 硬锁唯一权威在 `crates/input-runtime`**：`~70 ms` `Provisional` 防闪窗、`Presented` 后硬锁槽 0（迟到神经回包只重排槽 `1..`）、暖机快敲空格有界等待（`55 ms`）全部由 Rust 运行时状态机控制，宿主 UI 只能轮询 `ShurufaViewSnapshot` 并按回调重绘。
3. **配置唯一真源为 `config.json`**：设置面板与输入法在同一 `Shurufa.app` 进程内运行，通过 `client-core` 读写单一 `config.json`，不再维护双存储合并监听或跨进程 IPC；`client-*` 支撑 crate 不反向依赖 `engine` 或 AppKit。
4. **原生宿主与引擎之间的静态边界**：所有新增或修改的 C ABI 结构（`msime_client.h`）、云候选超时预算（`client-core::cloud::candidates`）及偏好键值对变更，均须通过 `scripts/test-*.py` 文本契约检查验证。

## 固定资源与许可证

- **版本与核心资源锁**：`shared/contracts/editions.json` 收敛为 `["full", "shurufa"]`，随包桌面资源由 `resources/editions/shurufa.lock.json` 固定校验并在构建时通过 `platforms/macos/stage-resources.sh` 装配；轻量笔画词库 `msime-stroke.db`（及许可证 `msime-rime_stroke_LICENSE.txt`）由 `scripts/fetch_stroke_dictionary.py` 拉取，连同 `build_lexicon_calibration` 生成的 `SLXC` v1 主词库只读权重校准边车 `shurufa-lexicon-calibration.bin` 一并装入 `Shurufa.app/Contents/Resources/language-dictionaries/`（由 `PinyinDatabase::open_for_runtime` 在读边界零分配挂载且尊重用户学习改写），旧 4.5 MB / 25 MB `safetensors` 模型仍保持移除。
- **OpenCC 简繁转换表**：由 `resources/opencc.lock.json` 固定 7 份表及许可证校验，`client-base/build.rs` 通过 `scripts/fetch_opencc.py` 在 `target/opencc/<commit>/` 缓存准备并内嵌，支持 `MSIME_OPENCC_OFFLINE=1` 离线构建。
- **符号与第三方声明**：`crates/engine/src/local/symbol_groups.tsv` 随仓库提交并受 `scripts/test-symbol-groups.py` 校验；所有内嵌与按需下载组件（OpenCC、SCOWL、symphonia、sherpa-onnx、TextStream/MLX、`Qwen3-0.6B`、万象 `.gram` 等）的来源、固定提交与许可证全文须同步登记在 `platforms/macos/resources/Licenses/THIRD_PARTY_NOTICES.txt` 与 [third-party.md](third-party.md)，网络与隐私边界见 [cloud-candidates.md](cloud-candidates.md)。

### Chime 整句建议

编号候选的语境首选在 `RimeTyping::settle` 中完成。宿主在首次字母前通过 IMK 或仅限指定区间的 AX 取得左侧文字，受保护字段不读取。读取前由 Rust 确认当前按键确实走 librime；快照只进入本地排名路径，切入混合英文不转交这段文字，进入受保护字段时清除两侧上下文和语境高亮。若同一组字在安全输入切换时换代，宿主处理当前按键前同步候选窗。当前组字结束或失焦后清除本轮快照。`ShurufaChime --rank` 使用同一套权重，对前十二条中实际覆盖完整输入、且逐字匹配全拼的候选作条件打分：比较「前文之后的文字以该候选开头」的对数概率（`platforms/macos/chime/prefix.rs`），对拼得出这段文字的词元序列求和，允许一个词元从前文尾部跨到候选上、候选的最后一个词元继续往后延伸，只算到领先者不可能被追上为止；选概率唯一最高的候选，并列或排在它前面的候选词表拼不出来时不换。它需要一串词元之后整张词表的分布，所以排名进程直接持有底层的 `MlxTransformer`，词元表 `Resources/Chime/pieces.tsv` 由 `scripts/prepare_chime.py` 从权重包的 `vocab.json` 生成。编号页和展开页共用被提升候选的原始身份，固定排位仍最后摆放。首次全拼获得有效前文时才启动独立排名进程，双拼继续把光标前文交给原内核。冷启动和已有请求在途时按键立即使用本机万象搭配，热打分最多等待 32 毫秒。未得到唯一语境答案时保留原排序。每个请求有独立应答通道，迟到的结果不会覆盖已显示的候选。

macOS 宿主在 librime 提供编号候选后，把当前未确认的拼音送入 `ShurufaChime` 的标准输入管道。独立服务常驻一份 Chime `v0.21.0` 的官方 12 层权重，使用 MLX Metal 和拼音约束搜索，只返回可按万象全拼逐字拼回的模型首选。每次只有一个推理在途，等待期间合并新的拼音，失效的回复由宿主丢弃。安全输入框不请求模型。

独立建议行有自己的焦点和点击身份；编号、翻页和普通空格继续由 librime 的候选身份寻址。确认建议时通过 `shurufa_session_select_chime` 核对会话代次，核心一次提交已锁定前缀及模型文本，保留简繁转换、跨次空格与提交反馈。无编号建议按方案文本上屏，不产生需要候选座位的 `candidate_selected` 事件。构建时 `scripts/prepare_chime.py` 校验锁定的源代码、权重和 Apple 运行库，打字时全程离线。签名后的装包检查用包里的真实权重核对一条整句和 `resources/eval/context-rank-v1.tsv` 的 20 条语境首选用例；逐词键入自然文本时语境首选换对、换错各多少由 `scripts/eval_context_first.py` 在 `resources/eval/context-words-ud-v1.tsv` 上度量。

## 本地验证体系

仓库通过 `.githooks/`（执行一次 `git config core.hooksPath .githooks` 启用）与两级本地门禁脚本保障质量：

```sh
bash scripts/verify-local.sh --quick   # 快速门禁：决策笔记校验 + run-checks.sh + workspace 编译 + macOS 主目标编译（加 --tier1 跑真模型门禁）
bash scripts/verify-local.sh           # 完整门禁：快速门禁 + workspace 单元测试 + clippy + 全量 macOS CTest + Tier 1 真模型评测门禁
bash scripts/eval-tier1.sh --require   # 独立运行 ~15s 端侧两阶段（Tier 0 + Qwen3-0.6B Metal）427 例端到端回归门禁
```

- **文本契约检查（`scripts/run-checks.sh`）**：自动发现并并发执行全部 `scripts/test-*.py`（包括格式、冲突标记、符号链接、文件锁、Edition 锁、OpenCC 校验、符号表、云候选预算、macOS 孤立源文件、设置窗口生命周期、`NSUserDefaults` 测试 suite 清理与 Tier 1 护栏集契约）。
- **macOS 原生测试套件（`target/macos-isolated`）**：通过 CMake/Ninja 配置 `MSIME_EDITION=shurufa`，由 `ctest --test-dir target/macos-isolated -E '^(textstream-real|textstream-protocol)$' --parallel 4 --output-on-failure` 运行全套原生单元与 UI 回归测试。
- **拼音转换与两阶段神经评测门禁（`convert_eval` + `tier1_eval`）**：`crates/input-runtime/examples/convert_eval` 评估纯统计层基线与分阶段归因；`crates/input-runtime/examples/tier1_eval`（由 `scripts/eval-tier1.sh` 驱动）在真实 `msime-pinyin.db` + 万象 `.gram` + `ShurufaNeuralService`（`Qwen3-0.6B` Metal）上联合守卫 `shurufa-spoken-v1.tsv`、`shurufa-tier1-guardrails-v1.tsv`（单字 6 边界矩阵、幻影异读、未测频整词、真错字召回控制组、中英混排与双音节 OOV 现代常用词共 6 组）及 `sentences-v2.tsv` 的准确率、误纠劫持率与热推理延迟。
