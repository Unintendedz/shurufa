#import "ChimeSuggestion.h"
#import "../core/DiagnosticLog.h"
#import <fcntl.h>
#import <poll.h>
#import <unistd.h>
#include <cmath>

@implementation MSIMEChimeSuggestion {
    NSURL *_contents;
    dispatch_queue_t _worker;
    BOOL _busy;
    dispatch_block_t _pending;
    NSTask *_task;
    NSFileHandle *_input;
    NSFileHandle *_output;
    NSTimeInterval _retryAfter;
}

+ (instancetype)shared {
    static MSIMEChimeSuggestion *service;
    static dispatch_once_t once;
    dispatch_once(&once, ^{ service = [[MSIMEChimeSuggestion alloc] initWithContentsURL:
        [NSBundle.mainBundle.bundleURL URLByAppendingPathComponent:@"Contents"]]; });
    return service;
}

- (instancetype)initWithContentsURL:(NSURL *)contents {
    if ((self = [super init])) {
        _contents = [contents copy];
        _worker = dispatch_queue_create("dev.shurufa.chime", DISPATCH_QUEUE_SERIAL);
    }
    return self;
}

- (BOOL)startWorker {
    if (_task.running) return YES;
    NSTask *task = [NSTask new];
    task.executableURL = [_contents URLByAppendingPathComponent:@"Helpers/ShurufaChime"];
    task.arguments = @[[_contents URLByAppendingPathComponent:@"Resources/Chime"].path];
    NSPipe *input = [NSPipe pipe], *output = [NSPipe pipe];
    task.standardInput = input;
    task.standardOutput = output;
    task.standardError = NSFileHandle.fileHandleWithNullDevice;
    if (![task launchAndReturnError:nil]) return NO;
    _input = input.fileHandleForWriting;
    _output = output.fileHandleForReading;
    fcntl(_input.fileDescriptor, F_SETNOSIGPIPE, 1);
    _task = task;
    return YES;
}

- (NSString *)decode:(NSString *)pinyin {
    NSTimeInterval now = NSProcessInfo.processInfo.systemUptime;
    if (now < _retryAfter) return nil;
    if (![self startWorker]) {
        _retryAfter = now + 5;
        msime_macos_diagnostic_write("chime helper unavailable");
        return nil;
    }
    NSData *request = [[pinyin stringByAppendingString:@"\n"] dataUsingEncoding:NSUTF8StringEncoding];
    NSMutableData *data = [NSMutableData data];
    if ([_input writeData:request error:nil]) {
        // 包括首轮 Metal 初始化。超时后释放服务，稍后可重启，编号候选照常工作。
        NSTimeInterval deadline = now + 15;
        for (;;) {
            int remaining = (int)((deadline - NSProcessInfo.processInfo.systemUptime) * 1000);
            if (remaining <= 0) break;
            struct pollfd fd = { _output.fileDescriptor, POLLIN, 0 };
            int ready = poll(&fd, 1, remaining);
            if (ready < 0 && errno == EINTR) continue;
            if (ready <= 0) break;
            uint8_t chunk[4096];
            ssize_t count = read(_output.fileDescriptor, chunk, sizeof(chunk));
            if (count < 0 && errno == EINTR) continue;
            if (count <= 0) break;
            [data appendBytes:chunk length:(NSUInteger)count];
            if (chunk[count - 1] == '\n') {
                data.length -= 1;
                return [[NSString alloc] initWithData:data encoding:NSUTF8StringEncoding];
            }
        }
    }
    [_input closeFile];
    [_output closeFile];
    if (_task.running) [_task terminate];
    _task = nil;
    _retryAfter = NSProcessInfo.processInfo.systemUptime + 5;
    msime_macos_diagnostic_write("chime helper did not return a complete reply");
    return nil;
}

- (void)pump {
    if (_busy || !_pending) return;
    dispatch_block_t next = _pending;
    _pending = nil;
    next();
}

- (void)suggest:(NSString *)pinyin current:(BOOL (^)(void))current reply:(void (^)(NSString *))reply {
    [self enqueue:pinyin current:current retryOnce:YES reply:reply];
}

- (void)enqueue:(NSString *)pinyin current:(BOOL (^)(void))current retryOnce:(BOOL)retry reply:(void (^)(NSString *))reply {
    // 模型忙时只保留最近的一串，快打不会排出一队过期的工作。
    __weak MSIMEChimeSuggestion *weakSelf = self;
    _pending = ^{
        MSIMEChimeSuggestion *owner = weakSelf;
        if (!owner || !current()) return;
        owner->_busy = YES;
        dispatch_async(owner->_worker, ^{
            NSString *word = [owner decode:pinyin];
            NSTimeInterval delay = MAX(0.0, owner->_retryAfter - NSProcessInfo.processInfo.systemUptime);
            dispatch_async(dispatch_get_main_queue(), ^{
                owner->_busy = NO;
                if (current()) {
                    // 空字符串是有效的「没有建议」。只有服务失败且这段组字仍在时才重试一次。
                    if (!word && retry) {
                        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)std::ceil(delay * NSEC_PER_SEC)),
                            dispatch_get_main_queue(), ^{
                                if (current()) [owner enqueue:pinyin current:current retryOnce:NO reply:reply];
                            });
                    } else reply(word);
                }
                [owner pump];
            });
        });
    };
    [self pump];
}
@end
