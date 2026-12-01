#pragma once
#import <Foundation/Foundation.h>

// 主线程提交最新拼音。服务在后台复用同一份权重，回调回到主线程。
@interface MSIMEChimeSuggestion : NSObject
+ (instancetype)shared;
- (instancetype)initWithContentsURL:(NSURL *)contents;
- (void)suggest:(NSString *)pinyin current:(BOOL (^)(void))current reply:(void (^)(NSString *))reply;
@end
