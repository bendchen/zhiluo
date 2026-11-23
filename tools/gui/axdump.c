// axdump.c —— 遍历某个进程的可访问性（AX）树，输出角色与文本。
//
// 为什么不用截图：本机**屏幕录制权限未开**（screencapture 直接失败），
// 而 AX 树只要「辅助功能」权限（本机已开：wizact move 回读一致）。
// AX 树给的是**控件真实文案**，比截图目测更硬。
#include <ApplicationServices/ApplicationServices.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static void pstr(const char *tag, CFStringRef s) {
    if (!s) return;
    const char *c = CFStringGetCStringPtr(s, kCFStringEncodingUTF8);
    if (!c || !*c) return;
    printf(" %s=%s", tag, c);
}

static void dump(AXUIElementRef el, int depth) {
    if (!el || depth > 14) return;
    CFStringRef role = NULL, title = NULL, label = NULL, value = NULL, desc = NULL, ph = NULL;
    AXUIElementCopyAttributeValue(el, kAXRoleAttribute, (CFTypeRef *)&role);
    AXUIElementCopyAttributeValue(el, kAXTitleAttribute, (CFTypeRef *)&title);
    AXUIElementCopyAttributeValue(el, CFSTR("AXLabel"), (CFTypeRef *)&label);
    AXUIElementCopyAttributeValue(el, kAXValueAttribute, (CFTypeRef *)&value);
    AXUIElementCopyAttributeValue(el, kAXDescriptionAttribute, (CFTypeRef *)&desc);
    AXUIElementCopyAttributeValue(el, CFSTR("AXPlaceholderValue"), (CFTypeRef *)&ph);

    const char *r = role ? CFStringGetCStringPtr(role, kCFStringEncodingUTF8) : "";
    int has_text = 0;
    if (title) { const char *c = CFStringGetCStringPtr(title, kCFStringEncodingUTF8); has_text |= (c && *c); }
    if (label) { const char *c = CFStringGetCStringPtr(label, kCFStringEncodingUTF8); has_text |= (c && *c); }
    if (value) { const char *c = CFStringGetCStringPtr(value, kCFStringEncodingUTF8); has_text |= (c && *c); }
    if (desc)  { const char *c = CFStringGetCStringPtr(desc,  kCFStringEncodingUTF8); has_text |= (c && *c); }
    if (ph)    { const char *c = CFStringGetCStringPtr(ph,    kCFStringEncodingUTF8); has_text |= (c && *c); }

    if (has_text) {
        printf("%*s[%s]", depth * 2, "", r);
        pstr("title", title);
        pstr("label", label);
        pstr("value", value);
        pstr("desc", desc);
        pstr("ph", ph);
        printf("\n");
    }
    if (role) CFRelease(role);
    if (title) CFRelease(title);
    if (label) CFRelease(label);
    if (value) CFRelease(value);
    if (desc) CFRelease(desc);
    if (ph) CFRelease(ph);

    CFArrayRef children = NULL;
    if (AXUIElementCopyAttributeValue(el, kAXChildrenAttribute, (CFTypeRef *)&children) == kAXErrorSuccess && children) {
        CFIndex n = CFArrayGetCount(children);
        for (CFIndex i = 0; i < n; i++) {
            AXUIElementRef c = (AXUIElementRef)CFArrayGetValueAtIndex(children, i);
            dump(c, depth + 1);
        }
        CFRelease(children);
    }
}

int main(int argc, char **argv) {
    if (argc < 2) { fprintf(stderr, "usage: axdump <pid>\n"); return 2; }
    pid_t pid = (pid_t)atoi(argv[1]);
    AXUIElementRef app = AXUIElementCreateApplication(pid);
    if (!app) { fprintf(stderr, "AXUIElementCreateApplication failed\n"); return 1; }
    dump(app, 0);
    return 0;
}
