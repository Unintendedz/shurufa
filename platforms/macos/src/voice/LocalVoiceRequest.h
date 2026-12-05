#pragma once
#import <Foundation/Foundation.h>
#import "DoubaoVoiceRequest.h"
#import "TextStreamSupport.h"

NS_ASSUME_NONNULL_BEGIN

// Whether `path` is an installed on-device model: a directory the model installer finished, which it marks by writing msime-model.json last. A Whisper model file, a half-installed directory or a path the user has since moved is not one.
FOUNDATION_EXPORT BOOL MSIMELocalVoiceModelDirectory(NSString * _Nullable path);

// The msime-voice-local helper this process spawns: MSIME_VOICE_LOCAL_HELPER when set (tests point it at a build tree), otherwise the copy bundled beside the input method's executable in Contents/MacOS. Nil when neither is an executable file.
FOUNDATION_EXPORT NSString * _Nullable MSIMELocalVoiceHelperPath(void);

// 辅助进程要加载的 sherpa-onnx 运行库，作为 `--runtime` 传给它。空字符串表示不必指定：输入法 bundle 的 Contents/Frameworks 里自带运行库（开发构建，以及锁文件还没固定重签运行库时的发布包），或者设了 MSIME_VOICE_LOCAL_HELPER（测试用的辅助进程替身不加载运行库），辅助进程按 shared/voice/LocalAsr.cpp 的顺序自己找。省略了运行库的发布包里，是设置应用下载到 `hostOptions` 的 `preferences_directory` 下 resource-packs/voice-runtime-macos/ 的那一份，只在共享层报告这个资源包已完整安装、且它是普通文件时采用；它由本项目的 Developer ID 签名，hardened runtime 的库验证才放行。都没有时为 nil。
FOUNDATION_EXPORT NSString * _Nullable MSIMELocalVoiceRuntimePath(NSDictionary * _Nullable hostOptions);

// 通过 msime-voice-local 辅助进程（shared/voice/LocalAsrHelper.cpp）进行本机流式识别。输入法运行在每个接受文字输入的应用里，所以语音模型和 sherpa-onnx 运行时都放在辅助进程里，从不放进本进程；一个辅助进程服务所有请求，空闲后自行退出。
//
// `options` 是控制器的语音查询：`asr_model_path` 必须是已安装的模型目录，`language` 原样透传。`hostOptions` 是会话的宿主选项，用来读取用户的词库词作为热词：对原生支持热词的模型直接交给模型，对清单写明 `"hotwords": "pinyin"` 的模型则经 client-providers 的拼音纠错作用到最终文本上。只能使用一次；回调在主线程上执行。
@interface MSIMELocalVoiceRequest : NSObject <MSIMEStreamingVoiceRequest>
- (nullable instancetype)initWithOptions:(NSDictionary *)options
                             hostOptions:(nullable NSDictionary *)hostOptions
                                   error:(NSError **)error;
// TextStream：同一套协议，换成随包启动器和固定的模型目录；`options` 只用到 `language`。
- (nullable instancetype)initWithTextStreamOptions:(NSDictionary *)options
                                       hostOptions:(nullable NSDictionary *)hostOptions
                                             error:(NSError **)error;
// 可选双态流式预览回调：分别回传已定稿 `finalized` 与草稿 `draft`，保留原有 `MSIMEDoubaoResult` 回调语义不变。
@property(nonatomic, copy, nullable) void (^partialStateHandler)(NSString *finalized, NSString *draft);
// TextStream 是否启用多模态上下文与自定义热词声学偏置（默认关闭，非密码框由控制器按需开启）。
@property(nonatomic, assign) BOOL enableTextStreamBiasing;
// 可选脱敏前台上下文快照 JSON（与 Rust `VoiceContextSnapshot` 对齐，密码框下必须含 `is_secure_field: @YES`）。
@property(nonatomic, copy, nullable) NSDictionary<NSString *, id> *contextSnapshotJSON;
// 最近一次流式事件中的定稿文本、草稿文本与最终识别指标（`audio_ms`/`speech_ms`/`asr_ms`/`segment_count`）。
@property(nonatomic, copy, readonly, nullable) NSString *lastFinalizedText;
@property(nonatomic, copy, readonly, nullable) NSString *lastDraftText;
@property(nonatomic, copy, readonly, nullable) NSDictionary<NSString *, id> *lastFinalMetrics;
@end

NS_ASSUME_NONNULL_END
