// Attaches a 1600x900 display from another program. To SideScreen it looks
// like a second monitor: it did not create it itself. Runs until killed.
#import <CoreGraphics/CoreGraphics.h>
#import <Foundation/Foundation.h>

@interface CGVirtualDisplayDescriptor : NSObject
@property(retain) NSString *name;
@property unsigned int maxPixelsWide, maxPixelsHigh, productID, vendorID, serialNum;
@property CGSize sizeInMillimeters;
@property(retain) dispatch_queue_t queue;
@end
@interface CGVirtualDisplayMode : NSObject
- (instancetype)initWithWidth:(unsigned)w height:(unsigned)h refreshRate:(double)hz;
@end
@interface CGVirtualDisplaySettings : NSObject
@property unsigned int hiDPI;
@property(retain) NSArray *modes;
@end
@interface CGVirtualDisplay : NSObject
@property(readonly) unsigned int displayID;
- (instancetype)initWithDescriptor:(CGVirtualDisplayDescriptor *)d;
- (BOOL)applySettings:(CGVirtualDisplaySettings *)s;
@end

int main(void) {
    @autoreleasepool {
        CGVirtualDisplayDescriptor *d = [NSClassFromString(@"CGVirtualDisplayDescriptor") new];
        d.name = @"Second Monitor";
        d.maxPixelsWide = 1600;
        d.maxPixelsHigh = 900;
        d.sizeInMillimeters = CGSizeMake(500, 281);
        d.productID = 0x1234;
        d.vendorID = 0x5678;
        d.serialNum = 77;
        d.queue = dispatch_queue_create("second", NULL);
        CGVirtualDisplay *display = [[NSClassFromString(@"CGVirtualDisplay") alloc] initWithDescriptor:d];
        CGVirtualDisplaySettings *s = [NSClassFromString(@"CGVirtualDisplaySettings") new];
        s.modes = @[ [[NSClassFromString(@"CGVirtualDisplayMode") alloc] initWithWidth:1600 height:900 refreshRate:60] ];
        if (![display applySettings:s]) return 1;
        printf("%u\n", display.displayID);
        fflush(stdout);
        dispatch_main();
    }
}
