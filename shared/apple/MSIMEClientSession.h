#import <Foundation/Foundation.h>
#include "msime_client.h"

NS_ASSUME_NONNULL_BEGIN

/// Foundation adapter for macOS input controllers and iOS keyboard extensions.
/// Construct and use on the main thread. No Tauri process is required.
@interface MSIMEClientSession : NSObject
/// 不创建会话的跨次空格策略；文档读取由宿主获准后完成。
+ (nullable NSDictionary *)crossCommitSpacingRequest:(NSDictionary *)request;
typedef void (^MSIMEVoiceProviderUpdate)(NSString *text, BOOL final);
typedef void (^MSIMEVoiceProviderPhase)(NSUInteger phase);
/// The validated creation options, copied for native maintenance UI; never mutable by callers.
@property(nonatomic, readonly) NSDictionary<NSString *, id> *hostOptions;
- (nullable instancetype)initWithOptions:(NSDictionary<NSString *, id> *)options error:(NSError **)error;
- (instancetype)init NS_UNAVAILABLE;
- (nullable NSDictionary<NSString *, id> *)setFocused:(BOOL)focused error:(NSError **)error;
/// Returns the current View, not a transition; preserves live composition.
- (nullable NSDictionary<NSString *, id> *)setChinesePunctuationEnabled:(BOOL)enabled error:(NSError **)error;
/// 中日英循环切换的目标（`msime_client_language_cycle`）：中 → 日 → 英 → 中，顺序和「有组字时先上屏」在
/// `crates/client-core/src/language_cycle.rs`。返回 null 表示这一键不循环（开关关着），宿主照旧自己处理；
/// 返回 `{mode, scheme, commit_raw}` 时按它执行。`lastChineseScheme` 是 `last_chinese_scheme` 的引擎方案编号，
/// -1 表示还没记下。
- (nullable NSDictionary *)languageCycleEnabled:(BOOL)enabled
                                           mode:(uint8_t)mode
                                         scheme:(uint8_t)scheme
                              lastChineseScheme:(int8_t)lastChineseScheme
                                 hasComposition:(BOOL)hasComposition;
/// Returns a View; updates Engine paired-punctuation behavior without persisting preferences.
- (nullable NSDictionary<NSString *, id> *)setPairedPunctuationEnabled:(BOOL)enabled error:(NSError **)error;
/// Tell the Engine a pair this host closed on its own is finished.
///
/// Book title marks nest: the Engine counts how many 《 are open so that one typed inside another
/// comes out 〈. A host that supplies 》 itself never sends the `>` that would unwind that count, so
/// without this the next 《》 the user types degrades into 〈〉. The reference calls its own
/// `BalanceNestPairAfterAutoClose` at the same point and for the same reason.
- (BOOL)balancePairedPunctuationAfterAutoClose:(uint8_t)opening error:(NSError **)error;
/// Returns a View; lock is follow, chinese, or english and maps to the Engine's 0/1/2 values.
- (nullable NSDictionary<NSString *, id> *)setPunctuationLock:(NSString *)lock error:(NSError **)error;
/// Returns a View (not a transition). Finish composition before changing mode.
- (nullable NSDictionary *)setDedicatedEnglishEnabled:(BOOL)enabled error:(NSError **)error;
/// Compatibility selector with the same session-mode restoration behavior.
- (nullable NSDictionary *)setEnglishMode:(BOOL)enabled error:(NSError **)error;
/// Returns a View; remembers an explicit live width override across recreation.
- (nullable NSDictionary *)setCharacterWidthFull:(BOOL)fullwidth error:(NSError **)error;
/// 报告大写锁定状态（`msime_client_set_caps_lock`）。会话重建后自动恢复。
- (BOOL)setCapsLockEnabled:(BOOL)enabled error:(NSError **)error;
/// 组字开始前同步光标左侧现成文本（`msime_client_set_surrounding_context`）；空闲调用不产生候选。
- (BOOL)setSurroundingContext:(NSString *)context error:(NSError **)error;
- (BOOL)ranksContextForCharacter:(uint8_t)key;
- (BOOL)setKeyContext:(nullable NSString *)context character:(uint8_t)key error:(NSError **)error;
/// 组字开始前同步光标右侧同行现成后文（`msime_client_set_following_context`），供句中补字双向消歧。
- (BOOL)setFollowingContext:(NSString *)context error:(NSError **)error;
/// 同步前台应用标识（`msime_client_set_app_bundle_id`），在引擎内存中映射为粗粒度 `AppScope` 场景桶，原始标识不落盘。
- (BOOL)setAppBundleID:(nullable NSString *)bundleID error:(NSError **)error;
- (nullable NSDictionary<NSString *, id> *)typeASCII:(uint8_t)character shift:(BOOL)shift error:(NSError **)error;
/// Finish the highlighted composition and append a literal ASCII punctuation mark.
- (nullable NSDictionary<NSString *, id> *)punctuationASCII:(uint8_t)ascii error:(NSError **)error;
/// Apply the Engine's punctuation policy to an ASCII punctuation mark.
- (nullable NSDictionary<NSString *, id> *)punctuation:(uint8_t)ascii error:(NSError **)error;
/// Resolve smart punctuation using the host's preceding Unicode scalar.
- (nullable NSDictionary<NSString *, id> *)punctuation:(uint8_t)ascii preceding:(uint32_t)preceding error:(NSError **)error;
- (nullable NSDictionary<NSString *, id> *)command:(uint32_t)command error:(NSError **)error;
/// Clears this session's Engine candidate cache and returns the refreshed transition.
- (nullable NSDictionary<NSString *, id> *)resetCacheWithError:(NSError **)error;
- (nullable NSDictionary<NSString *, id> *)selectGeneration:(uint64_t)generation index:(NSUInteger)index error:(NSError **)error;
- (nullable NSDictionary *)selectEdgeGeneration:(uint64_t)generation index:(NSUInteger)index edge:(uint8_t)edge error:(NSError **)error;
/// 当前这一代的完整候选（`msime_client_all_candidates`）：{session, generation, preedit, candidates:[Candidate...]}，candidates 带全局 ID，不只是当前页。
- (nullable NSDictionary *)allCandidatesWithError:(NSError **)error;
/// 宿主按宽度排出的一行与固定分页不同时，报出这一代里显示的候选序号（`msime_client_set_display_page`，来自 allCandidatesWithError: 的 id.index，最多 256 个）：二三候选键、五笔自定义选词键和翻译查询按这一行；空数组清掉。返回 {applied}。
- (nullable NSDictionary *)setDisplayPageGeneration:(uint64_t)generation indices:(NSArray<NSNumber *> *)indices error:(NSError **)error;
/// 选 allCandidatesWithError: 复制出来的任意一项（`msime_client_select_any_candidate`）；generation 必须是那次复制时的一代，过期时由 Engine 拒绝。
- (nullable NSDictionary *)selectAnyCandidateGeneration:(uint64_t)generation index:(NSUInteger)index error:(NSError **)error;
- (nullable NSDictionary *)pinGeneration:(uint64_t)generation index:(NSUInteger)index error:(NSError **)error;
- (nullable NSDictionary *)removeGeneration:(uint64_t)generation index:(NSUInteger)index error:(NSError **)error;
- (nullable NSDictionary *)fixGeneration:(uint64_t)generation index:(NSUInteger)index position:(uint8_t)position error:(NSError **)error;
- (nullable NSDictionary *)clearPositionGeneration:(uint64_t)generation index:(NSUInteger)index error:(NSError **)error;
- (nullable NSDictionary<NSString *, id> *)viewWithError:(NSError **)error;
/// 零拷贝 C 结构体视图与转换快照（指针借用会话内部缓冲，有效至同一会话下一次视图或派发调用）。
- (nullable const ShurufaViewSnapshot *)viewSnapshotWithError:(NSError **)error;
- (nullable const ShurufaTransitionSnapshot *)typeASCIISnapshot:(uint8_t)character shift:(BOOL)shift error:(NSError **)error;
- (nullable const ShurufaTransitionSnapshot *)commandSnapshot:(uint32_t)command error:(NSError **)error;
- (nullable const ShurufaTransitionSnapshot *)punctuationSnapshot:(uint8_t)character
                                                        preceding:(uint32_t)preceding
                                                     hasPreceding:(BOOL)hasPreceding
                                                     literalASCII:(BOOL)literalASCII
                                                            error:(NSError **)error;
- (nullable const ShurufaTransitionSnapshot *)selectChime:(NSString *)text generation:(uint64_t)generation error:(NSError **)error;
- (nullable const ShurufaTransitionSnapshot *)selectSnapshotGeneration:(uint64_t)generation
                                                                 index:(NSUInteger)index
                                                                 error:(NSError **)error;
- (nullable const ShurufaTransitionSnapshot *)selectAnyCandidateSnapshotGeneration:(uint64_t)generation
                                                                             index:(NSUInteger)index
                                                                             error:(NSError **)error;
- (nullable const ShurufaTransitionSnapshot *)selectEdgeSnapshotGeneration:(uint64_t)generation
                                                                     index:(NSUInteger)index
                                                                      edge:(uint8_t)edge
                                                                     error:(NSError **)error;
- (nullable const ShurufaTransitionSnapshot *)setFocusedSnapshot:(BOOL)focused error:(NSError **)error;
- (nullable const ShurufaViewSnapshot *)pollNeuralSnapshotReady:(nullable BOOL *)ready
                                                          moved:(nullable BOOL *)moved
                                                          error:(NSError **)error;
- (nullable const ShurufaViewSnapshot *)flushProvisionalNeuralSnapshotFlushed:(nullable BOOL *)flushed
                                                                       error:(NSError **)error;
/// 配置并启用或关闭 Shurufa 端侧神经服务（由纯 Rust 运行时管理独立子进程、UDS 二进制帧、
/// 50 ms Prefill 防抖、~28 ms Provisional 防闪窗与热态 Space 条件变量有界等待）。
@property (nonatomic, readonly) BOOL neuralV2Enabled;
- (nullable NSDictionary *)configureNeuralServiceWithOptions:(nullable NSDictionary<NSString *, id> *)options
                                               updateHandler:(nullable void (^)(uint64_t generation))updateHandler
                                                       error:(NSError **)error;
/// 主线程收到神经服务唤醒通知后轮询两阶段状态机；若 `ready` 为真，调用方应以返回的 `view` 重绘候选窗。
- (nullable NSDictionary *)pollNeuralWithError:(NSError **)error;
/// 在 ~28 ms Provisional 期内按下非字母控制键时立即冲刷至 `Presented` 态并返回最新视图。
- (nullable NSDictionary *)flushProvisionalNeuralWithError:(NSError **)error;
/// 启用或关闭 Shurufa v2 Tier 1 两阶段异步神经解码。
- (BOOL)setNeuralV2Enabled:(BOOL)enabled error:(NSError **)error;
/// 取出当前代次的 Tier 1 神经解码请求 JSON 字典；无请求时返回 nil（且 error 为 nil）。
- (nullable NSDictionary *)takeNeuralRequestWithError:(NSError **)error;
/// 读取当前会话完整保留标点/空格的 512 字上文，用于空闲 50 ms 预热端侧 KV-Cache。
- (nullable NSString *)neuralPrefillContextWithError:(NSError **)error;
/// 将 Tier 1 神经服务回包 JSON 字节交给纯 Rust 引擎执行统一概率融合与排座。
- (nullable NSDictionary *)applyNeuralResponseData:(NSData *)responseData
                                         lockSlot0:(BOOL)lockSlot0
                                             error:(NSError **)error;
/// Copied Engine query, or nil when ineligible. Does not perform network I/O.
- (nullable NSDictionary *)onlineQueryWithError:(NSError **)error;
/// Build a descriptor for the copied query using this session's current AI
/// credentials. The shared host validates query/config identity; never log it.
- (nullable NSDictionary *)aiRequestForQuery:(NSDictionary *)query error:(NSError **)error;
+ (nullable NSString *)cloudRequestURLForQuery:(NSDictionary *)query error:(NSError **)error;
/// Shared bounded parser and stale-query guard; returns {applied,view}.
- (nullable NSDictionary *)applyCloudResponse:(NSData *)body query:(NSDictionary *)query error:(NSError **)error;
/// Apply a copied cloud (source=0) or AI (source=1) string batch on the session thread.
/// Engine validates candidate limit, eligibility and query identity. No network I/O.
- (nullable NSDictionary *)applyOnlineCandidates:(NSArray<NSString *> *)candidates source:(NSUInteger)source
                                           query:(NSDictionary *)query error:(NSError **)error;
/// AI 回答为空、失败，或 applyOnlineCandidates 没有采用时宿主会调用它。共享内核不再放 AI 占位行，这个入口为已发布的宿主留着：参数照旧校验（source 只认 0 和 1），合法调用一律返回 {applied: false, view}，不改候选、不换代。
- (nullable NSDictionary *)resolveOnlineCandidatesForSource:(NSUInteger)source
                                                     query:(NSDictionary *)query error:(NSError **)error;
/// Copied enabled translation query, or nil when no candidates are eligible.
/// May contain custom/Tencent credentials for native transport; never log it.
- (nullable NSDictionary *)translationQueryWithError:(NSError **)error;
/// Pure descriptor construction. Contains optional credentials; never log it.
+ (nullable NSDictionary *)customTranslationHTTPRequest:(NSDictionary *)request error:(NSError **)error;
/// Signed Tencent descriptor. Send body_utf8 unchanged; never log credentials.
+ (nullable NSDictionary *)tencentTranslationHTTPRequest:(NSDictionary *)request error:(NSError **)error;
/// Signed NiuTrans v2 form descriptor. Send body_utf8 unchanged; never log it.
+ (nullable NSDictionary *)niuTransTranslationHTTPRequest:(NSDictionary *)request error:(NSError **)error;
/// OpenAI 兼容的 AI 翻译请求描述器；描述器带凭据，不得记录。
+ (nullable NSDictionary *)aiTranslationHTTPRequest:(NSDictionary *)request error:(NSError **)error;
+ (nullable NSString *)parseNiuTransTranslationResponse:(NSData *)body error:(NSError **)error;
+ (nullable NSString *)parseAITranslationResponse:(NSData *)body error:(NSError **)error;
/// A gloss this host produced itself, formatted as provider replies are: whitespace collapsed, ends trimmed. nil when nothing usable is left.
+ (nullable NSString *)formatTranslationGloss:(NSString *)gloss error:(NSError **)error;
/// Pure AI descriptor with credentials; never log it or follow HTTP redirects.
+ (nullable NSDictionary *)aiHTTPRequest:(NSDictionary *)request error:(NSError **)error;
+ (nullable NSArray<NSString *> *)parseAIResponse:(NSData *)body limit:(NSUInteger)limit error:(NSError **)error;
/// Worker-only private disk I/O; same bounded request as msime_client_learned_translation_request.
/// Supply a private user directory, never packaged resources. Do not log learned text.
+ (nullable NSDictionary *)learnedTranslationRequest:(NSDictionary *)request error:(NSError **)error;
/// Exact batch positions: NSString or NSNull. nil means an invalid response.
+ (nullable NSArray *)parseTencentTranslationResponse:(NSData *)body expectedCount:(NSUInteger)count error:(NSError **)error;
/// Pure script/direction filtering for {target_language,candidates:[{text,source}]}.
+ (nullable NSArray<NSDictionary *> *)customTranslationPlan:(NSDictionary *)request error:(NSError **)error;
/// Parse only a successful HTTP response; nil without error means no usable translation.
+ (nullable NSString *)parseCustomTranslationResponse:(NSData *)body error:(NSError **)error;
/// Whether a custom (DeepLX-compatible) or NiuTrans reply reports a failure - malformed, a non-200 code, errorCode/errorMsg - rather than an answer. The parsers return nil for both a failure and an answer with no text; only answers may be negative-cached.
+ (BOOL)customTranslationReplyFailed:(NSData *)body;
+ (BOOL)niuTransTranslationReplyFailed:(NSData *)body;
/// Offline dictionary lookup; may run on a worker with copied {generation,candidates:[{text,source}]}.
+ (nullable NSDictionary *)candidateGlossRequest:(NSDictionary *)request resources:(NSString *)resources error:(NSError **)error;
// {generation,items:[{text,language:"en"}]} -> {generation,pronunciations:[{text,language,pronunciation}]}; owns no session, for a worker queue.
+ (nullable NSDictionary *)pronunciationRequest:(NSDictionary *)request resources:(NSString *)resources error:(NSError **)error;
// {generation,texts:[...]} -> {generation,breakdowns:[{text,breakdown}]}: "我 I · 喜欢 to like · 你 you"; owns no session, for a worker queue.
+ (nullable NSDictionary *)glossBreakdownRequest:(NSDictionary *)request resources:(NSString *)resources error:(NSError **)error;
/// Apply on the originating session/thread only. A stale generation is ignored.
- (nullable NSDictionary *)applyTranslations:(NSArray<NSDictionary *> *)translations generation:(uint64_t)generation error:(NSError **)error;
/// Effect sounds and background music from this session's preferences.plugins, played by the host library on macOS (see msime_client_key_sound). These sit on the key path: they only queue a request, never block or read files, and answer whether one was queued. NO when nothing is switched on, the session is closed, or the platform does not play (iOS). Never call them for a key typed into a secure field.
/// 会话用 setLifecycle: 打开 MSIME_LIFECYCLE_FEEDBACK 之后，keySound:、commitSound、setMusicActive: 和 typingEffect: 的事件 0-4 都变成空操作，改由下面的生命周期调用驱动；typingEffect: 的事件 5 仍由宿主调用。
/// keyClass is 0 for any other key, 1 space, 2 enter, 3 backspace.
- (BOOL)keySound:(uint32_t)keyClass;
/// Call when a transition commits text; plays the commit sample or advances a melody that follows commits.
- (BOOL)commitSound;
/// YES while the input method is active in a field that is not secure; music plays only in between.
- (BOOL)setMusicActive:(BOOL)active;
/// The typing effect of one key or commit to draw (msime_client_typing_effect): event 0-3 the key class, 4 a commit, 5 a backspace by another route, with 0x100 for an auto-repeat and 0x200 to keep the tier-up sound quiet. Answers the packed combo count, tier-up bit and style; 0 when effects and the combo counter are off or the session is closed. Also for the key path; never for a key typed into a secure field.
- (uint32_t)typingEffect:(uint32_t)event;
/// 生命周期核心（msime_client_set_lifecycle、msime_client_key、msime_client_set_field_traits、msime_client_set_active，契约见 msime_client.h）。都在主线程、按键路径上调用：不分配要释放的内存，不读文件；会话已关闭、错线程或库内部出错时返回 0 或 NO。
/// 选择加入，返回实际启用的位。打开的位和最后报告的字段属性记在这里，词库快照替换会话后照样恢复到新会话上；激活状态不恢复，由宿主按自己的音乐归属重新报告。
- (uint32_t)setLifecycle:(uint32_t)flags;
/// setLifecycle: 最后一次实际启用的位；没选择加入时为 0。
@property(nonatomic, readonly) uint32_t lifecycleFlags;
/// 一次物理按下（位 0-6 是按键类别 0-3，MSIME_KEY_POINTER 是指针点选或翻页）。必须先于这个键的任何派发。FEEDBACK 下返回这个键的打字特效，位布局同 typingEffect:。
- (uint32_t)lifecycleKey:(uint32_t)key;
/// 报告字段属性（MSIME_TRAIT_*）。宿主在每个键之前比较一次，变了才调它，并且先于 lifecycleKey:。返回现在生效的属性。
- (uint32_t)setFieldTraits:(uint32_t)traits;
/// 输入法在这个会话里激活或停用；FEEDBACK 下由核心仲裁背景音乐的所有者。会话已选择加入时返回 YES。
- (BOOL)setLifecycleActive:(BOOL)active;
/// The session's resolved typing effect (msime_client_typing_effect_settings): {pack, issue, style, intensity, colors, duration_ms, particles, combo_counter}. It may read the selected effect pack's manifest, so call it after a preference update and after a focus-in, never per key.
- (nullable NSDictionary<NSString *, id> *)typingEffectSettingsWithError:(NSError **)error;
- (nullable NSDictionary<NSString *, id> *)setCandidatePageSize:(uint8_t)size error:(NSError **)error;
- (nullable NSDictionary<NSString *, id> *)updatePreferencesSnapshot:(NSDictionary<NSString *, id> *)snapshot error:(NSError **)error;
- (nullable NSDictionary<NSString *, id> *)startVoiceWithError:(NSError **)error;
- (BOOL)cancelVoiceWithError:(NSError **)error;
- (nullable NSDictionary<NSString *, id> *)applyVoiceText:(NSString *)text generation:(uint64_t)generation error:(NSError **)error;
/// User-owned provider socket boundary for cloud ASR; no credentials are logged.
- (nullable NSDictionary<NSString *, id> *)voiceProviderRequest:(NSDictionary *)query socket:(NSString *)socket error:(NSError **)error;
- (BOOL)voiceProviderStream:(NSDictionary *)query socket:(NSString *)socket update:(MSIMEVoiceProviderUpdate)update phase:(MSIMEVoiceProviderPhase)phase error:(NSError **)error;
- (BOOL)voiceProviderCancelSocket:(NSString *)socket generation:(uint64_t)generation error:(NSError **)error;
- (BOOL)voiceProviderStopSocket:(NSString *)socket generation:(uint64_t)generation error:(NSError **)error;
/// Decode a binary Doubao response frame without retaining frame bytes.
+ (nullable NSDictionary<NSString *, id> *)doubaoDecodeFrame:(NSData *)frame error:(NSError **)error;
+ (nullable NSData *)doubaoStartFrameEnableITN:(BOOL)enableITN
                                  punctuation:(BOOL)enablePunctuation
                                          DDC:(BOOL)enableDDC
                               boostingTable:(NSString *)boostingTable
                                       error:(NSError **)error;
+ (nullable NSData *)doubaoAudioFrameWithSequence:(int32_t)sequence
                                              PCM:(NSData *)pcm
                                            final:(BOOL)finalChunk
                                            error:(NSError **)error;
/// Management is separate from live sessions; call only after all sessions are closed.
+ (nullable NSDictionary<NSString *, id> *)dictionaryRequest:(NSDictionary<NSString *, id> *)request error:(NSError **)error;
/// 设置页的词库请求（`msime_client_settings_dictionary_announced`）：写操作先让输入宿主放开词库，整份文件的导入分批送出、合成一份报告，拒绝时 error 的描述是设置页的错误码（`dictionary_busy` 等）。维护租约第一次立起来时在调用线程上执行一次 `announce`。会阻塞，不要在主线程调用。
+ (nullable NSDictionary<NSString *, id> *)settingsDictionaryRequest:(NSDictionary<NSString *, id> *)request
                                                             announce:(nullable void (^)(void))announce
                                                                error:(NSError **)error;
/// 搜狗细胞词库转成标准 TSV 文本（`msime_client_dictionary_scel_text`），回答 `{name, category, entries, text}`；拒绝时 error 的描述是 `dictionary_scel_*` 或 `dictionary_too_large`。
+ (nullable NSDictionary<NSString *, id> *)scelText:(NSData *)bytes error:(NSError **)error;
+ (NSDictionary<NSString *, id> *)emojiCatalogRequest:(NSDictionary<NSString *, id> *)request;
+ (NSDictionary<NSString *, id> *)clipboardHistoryRequest:(NSString *)directory;
+ (NSDictionary<NSString *, id> *)enableClipboardHistoryRequest:(NSString *)directory;
+ (NSDictionary<NSString *, id> *)clipboardCaptureEnabledRequest:(NSString *)directory;
+ (NSDictionary<NSString *, id> *)removeClipboardHistoryRequest:(NSDictionary<NSString *, id> *)request;
+ (NSDictionary<NSString *, id> *)captureClipboardHistoryRequest:(NSDictionary<NSString *, id> *)request;
/// Prepare isolated Engine working data; call off the main thread and before creating sessions.
+ (nullable NSDictionary<NSString *, id> *)prepareHostWithResourcesDirectory:(NSString *)resourcesDirectory stateRoot:(NSString *)stateRoot error:(NSError **)error;
+ (nullable NSDictionary<NSString *, id> *)savePreferencesInDirectory:(NSString *)directory expectedRevision:(uint64_t)revision snapshot:(NSDictionary<NSString *, id> *)snapshot error:(NSError **)error;
/// Read the complete shared snapshot, including its current revision.
+ (nullable NSDictionary<NSString *, id> *)loadPreferencesInDirectory:(NSString *)directory error:(NSError **)error;
/// Repair a preferences document that is not well-formed JSON after backing it up beside itself; see msime_client_recover_preferences. Returns {recovered, snapshot, backup_path?, backup_name?, salvaged?}. Blocks on disk: call off the main thread.
+ (nullable NSDictionary<NSString *, id> *)recoverPreferencesInDirectory:(NSString *)directory error:(NSError **)error;
/// Start on main thread; disk/lock work runs in background, completion on main.
- (void)reloadPreferencesDirectory:(NSString *)directory completion:(void (^)(NSDictionary * _Nullable result, NSError * _Nullable error))completion;
- (BOOL)closeWithError:(NSError **)error;
@end

NS_ASSUME_NONNULL_END
