#import <Cocoa/Cocoa.h>

/// 判断视图是否为 Auroweave 自己的 Tauri 状态栏按钮。
/// Tauri 会在 NSStatusBarButton 下挂载 TaoTrayTarget 点击层，以它作为可靠边界，
/// 避免把同进程中的其他状态栏项目一起改写。
static BOOL is_auroweave_tray_button(NSView *view) {
    if (![view isKindOfClass:[NSButton class]]) return NO;

    Class trayTargetClass = NSClassFromString(@"TaoTrayTarget");
    if (!trayTargetClass) return NO;
    for (NSView *subview in ((NSButton *)view).subviews) {
        if ([subview isKindOfClass:trayTargetClass]) return YES;
    }
    return NO;
}

/// 在状态栏窗口树中只查找 Auroweave 自己的按钮。
static NSButton *find_auroweave_tray_button(NSView *view) {
    if (is_auroweave_tray_button(view)) {
        return (NSButton *)view;
    }
    for (NSView *subview in view.subviews) {
        NSButton *button = find_auroweave_tray_button(subview);
        if (button) return button;
    }
    return nil;
}

/// 上一次渲染的状态栏标题缓存，用于消除重复渲染导致的视图闪烁
static NSString *s_last_rendered_title = nil;

/// 设置 macOS 状态栏网速为双排定宽布局。
///
/// 布局与防抖策略：
/// 1. 内容去重防抖：若新文本与上次完全相同，直接跳过，零开销避免重排。
/// 2. 状态栏总宽度锁定：通过宿主 NSStatusItem.length 严格锁定为固定宽度 (76.0pt)，
///    无论网速数值由 0 变至 100M，在状态栏所占宽度分毫不差，彻底解决速度变化挤压左侧其他图标的问题。
/// 3. 当网速关闭或代理停用时，将 NSStatusItem.length 恢复为 NSSquareStatusItemLength，仅保留标准图标。
/// 4. 采用 8.0pt 等宽字体搭配 9.0pt 行高，上下行垂直对齐且自然居中，彻底消除闪烁。
void macos_set_tray_attributed_title(const char *text) {
    NSString *title = (text && strlen(text) > 0)
        ? [[NSString alloc] initWithUTF8String:text]
        : nil;

    dispatch_async(dispatch_get_main_queue(), ^{
        @autoreleasepool {
            NSString *effectiveTitle = title ? title : @"";

            // 1. 文本内容去重：若和上次完全相同，立即返回，消灭不必要的重绘
            if (s_last_rendered_title && [s_last_rendered_title isEqualToString:effectiveTitle]) {
                [title release];
                return;
            }
            [s_last_rendered_title release];
            s_last_rendered_title = [effectiveTitle copy];

            BOOL hasText = ([effectiveTitle length] > 0);
            NSAttributedString *attributedTitle = nil;
            if (hasText) {
                NSMutableParagraphStyle *paragraphStyle =
                    [[[NSMutableParagraphStyle alloc] init] autorelease];
                paragraphStyle.alignment = NSTextAlignmentLeft;
                paragraphStyle.minimumLineHeight = 9.0;
                paragraphStyle.maximumLineHeight = 9.0;
                paragraphStyle.lineBreakMode = NSLineBreakByClipping;
                paragraphStyle.lineSpacing = 0.0;
                paragraphStyle.paragraphSpacing = 0.0;
                paragraphStyle.hyphenationFactor = 0.0;

                NSDictionary *attributes = @{
                    NSFontAttributeName: [NSFont monospacedDigitSystemFontOfSize:9.0
                                                                          weight:NSFontWeightLight],
                    NSParagraphStyleAttributeName: paragraphStyle,
                    NSBaselineOffsetAttributeName: @(-3.2),
                };
                attributedTitle = [[[NSAttributedString alloc] initWithString:effectiveTitle
                                                                   attributes:attributes] autorelease];
            }

            for (NSWindow *window in [NSApplication sharedApplication].windows) {
                if (![window isKindOfClass:NSClassFromString(@"NSStatusBarWindow")]) continue;
                NSButton *button = find_auroweave_tray_button(window.contentView);
                if (!button) continue;

                // 获取宿主 NSStatusItem 并锁定宽度，彻底防止网速变化时推挤左侧其他菜单栏图标
                NSStatusItem *statusItem = nil;
                @try {
                    if ([button respondsToSelector:@selector(statusItem)]) {
                        statusItem = [button performSelector:@selector(statusItem)];
                    } else {
                        statusItem = [button valueForKey:@"statusItem"];
                    }
                } @catch (NSException *e) {
                    statusItem = nil;
                }

                if (hasText) {
                    if (statusItem) {
                        // 锁定状态栏总宽度（固定 82.0pt，容纳 18pt 图标 + 边距 + 56.5pt 等宽数字文字）
                        // 宽度严格恒定，无论网速如何变动，其左侧所有图标绝对纹丝不动
                        statusItem.length = 82.0;
                    }
                    [button setTitle:@""];
                    [button setAttributedTitle:attributedTitle];
                } else {
                    if (statusItem) {
                        // 无文本时恢复标准单图标正方形宽度
                        statusItem.length = NSSquareStatusItemLength;
                    }
                    [button setTitle:@""];
                    [button setAttributedTitle:[[[NSAttributedString alloc] initWithString:@""] autorelease]];
                }
            }

            [title release];
        }
    });
}

/// 提取指定可执行文件或 .app bundle 的原生 48x48 PNG Base64 图标
char* macos_get_app_icon_base64(const char* exe_path) {
    if (!exe_path || strlen(exe_path) == 0) return NULL;
    @autoreleasepool {
        NSString *path = [NSString stringWithUTF8String:exe_path];
        if (!path) return NULL;

        // 尝试定位 .app 根目录（如 /Applications/Google Chrome.app/Contents/MacOS/Google Chrome -> /Applications/Google Chrome.app）
        NSRange appRange = [path rangeOfString:@".app" options:NSCaseInsensitiveSearch | NSBackwardsSearch];
        NSString *targetPath = path;
        if (appRange.location != NSNotFound) {
            targetPath = [path substringToIndex:appRange.location + appRange.length];
        }

        if (![[NSFileManager defaultManager] fileExistsAtPath:targetPath]) {
            return NULL;
        }

        NSImage *icon = [[NSWorkspace sharedWorkspace] iconForFile:targetPath];
        if (!icon) return NULL;

        NSBitmapImageRep *rep = [[NSBitmapImageRep alloc]
            initWithBitmapDataPlanes:NULL
                          pixelsWide:48
                          pixelsHigh:48
                       bitsPerSample:8
                     samplesPerPixel:4
                            hasAlpha:YES
                            isPlanar:NO
                      colorSpaceName:NSDeviceRGBColorSpace
                         bytesPerRow:48 * 4
                        bitsPerPixel:32];

        if (!rep) return NULL;

        [NSGraphicsContext saveGraphicsState];
        [NSGraphicsContext setCurrentContext:[NSGraphicsContext graphicsContextWithBitmapImageRep:rep]];
        [icon drawInRect:NSMakeRect(0, 0, 48, 48)
                fromRect:NSZeroRect
               operation:NSCompositingOperationCopy
                fraction:1.0];
        [NSGraphicsContext restoreGraphicsState];

        NSData *pngData = [rep representationUsingType:NSBitmapImageFileTypePNG properties:@{}];

        if (!pngData || [pngData length] == 0) return NULL;

        NSString *base64 = [pngData base64EncodedStringWithOptions:0];
        NSString *dataUri = [NSString stringWithFormat:@"data:image/png;base64,%@", base64];

        const char *utf8 = [dataUri UTF8String];
        if (!utf8) return NULL;

        return strdup(utf8);
    }
}

/// 弹出 macOS 原生文件选择对话框，挑选应用程序（.app）或可执行文件
char* macos_pick_application_path(void) {
    __block char *result = NULL;
    void (^pickBlock)(void) = ^{
        @autoreleasepool {
            NSOpenPanel *panel = [NSOpenPanel openPanel];
            [panel setTitle:@"选择应用程序"];
            [panel setPrompt:@"选择"];
            [panel setCanChooseFiles:YES];
            [panel setCanChooseDirectories:NO];
            [panel setAllowsMultipleSelection:NO];
            [panel setTreatsFilePackagesAsDirectories:NO];
            NSURL *appsDir = [NSURL fileURLWithPath:@"/Applications" isDirectory:YES];
            if ([[NSFileManager defaultManager] fileExistsAtPath:@"/Applications"]) {
                [panel setDirectoryURL:appsDir];
            }
            [[NSApplication sharedApplication] activateIgnoringOtherApps:YES];
            if ([panel runModal] == NSModalResponseOK) {
                NSURL *url = [panel URL];
                if (url && [url path]) {
                    const char *utf8 = [[url path] UTF8String];
                    if (utf8) {
                        result = strdup(utf8);
                    }
                }
            }
        }
    };
    if ([NSThread isMainThread]) {
        pickBlock();
    } else {
        dispatch_sync(dispatch_get_main_queue(), pickBlock);
    }
    return result;
}

/// 读取 .app bundle 内 Info.plist 的 CFBundleExecutable 与展示名称（兼容 binary/XML plist）
/// 返回格式："<executable>\t<display_name>"，由调用方负责调用 macos_free_string 释放
char* macos_read_app_bundle_meta(const char* app_bundle_path) {
    if (!app_bundle_path || strlen(app_bundle_path) == 0) return NULL;
    @autoreleasepool {
        NSString *bundlePath = [NSString stringWithUTF8String:app_bundle_path];
        if (!bundlePath) return NULL;

        NSString *plistPath = [[bundlePath stringByAppendingPathComponent:@"Contents"]
            stringByAppendingPathComponent:@"Info.plist"];
        NSDictionary *dict = [NSDictionary dictionaryWithContentsOfFile:plistPath];
        if (!dict || ![dict isKindOfClass:[NSDictionary class]]) {
            return NULL;
        }

        NSString *execName = @"";
        id rawExec = [dict objectForKey:@"CFBundleExecutable"];
        if ([rawExec isKindOfClass:[NSString class]]) {
            execName = [(NSString *)rawExec stringByTrimmingCharactersInSet:
                [NSCharacterSet whitespaceAndNewlineCharacterSet]];
        }

        NSString *displayName = @"";
        id rawDisplay = [dict objectForKey:@"CFBundleDisplayName"];
        if ([rawDisplay isKindOfClass:[NSString class]]) {
            displayName = [(NSString *)rawDisplay stringByTrimmingCharactersInSet:
                [NSCharacterSet whitespaceAndNewlineCharacterSet]];
        }
        if ([displayName length] == 0) {
            id rawBundleName = [dict objectForKey:@"CFBundleName"];
            if ([rawBundleName isKindOfClass:[NSString class]]) {
                displayName = [(NSString *)rawBundleName stringByTrimmingCharactersInSet:
                    [NSCharacterSet whitespaceAndNewlineCharacterSet]];
            }
        }

        if ([execName length] == 0 && [displayName length] == 0) {
            return NULL;
        }

        NSString *sanitizedExec = [[execName stringByReplacingOccurrencesOfString:@"\t" withString:@" "]
            stringByReplacingOccurrencesOfString:@"\n" withString:@" "];
        sanitizedExec = [sanitizedExec stringByReplacingOccurrencesOfString:@"\r" withString:@" "];

        NSString *sanitizedDisp = [[displayName stringByReplacingOccurrencesOfString:@"\t" withString:@" "]
            stringByReplacingOccurrencesOfString:@"\n" withString:@" "];
        sanitizedDisp = [sanitizedDisp stringByReplacingOccurrencesOfString:@"\r" withString:@" "];

        NSString *combined = [NSString stringWithFormat:@"%@\t%@", sanitizedExec, sanitizedDisp];
        const char *utf8 = [combined UTF8String];
        if (!utf8) return NULL;
        return strdup(utf8);
    }
}

/// 释放由 C 分配的字符串内存
void macos_free_string(char *ptr) {
    if (ptr) {
        free(ptr);
    }
}
