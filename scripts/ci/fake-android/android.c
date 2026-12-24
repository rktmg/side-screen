/* A stand-in for the parts of Android that SideScreen calls, so that the real
 * app code can run and be tested on Linux. For tests only; never shipped.
 *
 * Real: everything in apps/android-client, the UI, the session, encryption and
 * sockets. Fake: windows, input queue, OpenGL, video decoder and Java. The
 * decoder does not decode: every access unit becomes a plain blue picture.
 *
 * Reads commands from standard input, one per line; see main(). */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <poll.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/eventfd.h>
#include <time.h>
#include <unistd.h>

#define CHECK(c) do { if (!(c)) { printf("FAKE ANDROID: check failed at line %d: %s\n", __LINE__, #c); fflush(stdout); abort(); } } while (0)
static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_t ui_thread;

/* ── ALooper ─────────────────────────────────────────────────────────── */
typedef int (*Callback)(int, int, void *);
typedef struct { int wake, fd; Callback cb; void *data; int input; } ALooper;
static __thread ALooper *mine;
ALooper *ALooper_prepare(int o) { (void)o; if (!mine) { mine = calloc(1, sizeof *mine); mine->wake = eventfd(0, EFD_NONBLOCK); mine->fd = -1; } return mine; }
ALooper *ALooper_forThread(void) { return mine; }
void ALooper_acquire(ALooper *l) { (void)l; }
void ALooper_wake(ALooper *l) { uint64_t v = 1; if (write(l->wake, &v, 8) < 0) {} }
int ALooper_addFd(ALooper *l, int fd, int id, int ev, Callback cb, void *d) { (void)ev; CHECK(id == -2 && cb); l->cb = cb; l->data = d; l->fd = fd; return 1; }
int ALooper_removeFd(ALooper *l, int fd) { CHECK(l->fd == fd); l->fd = -1; return 1; }
int ALooper_pollOnce(int ms, int *a, int *b, void **c) {
    (void)a; (void)b; (void)c;
    struct pollfd p[2] = {{mine->wake, POLLIN, 0}, {mine->fd, POLLIN, 0}};
    poll(p, mine->fd >= 0 ? 2 : 1, ms);
    uint64_t v; if (p[0].revents) { if (read(mine->wake, &v, 8) < 0) {} }
    if (mine->fd >= 0 && p[1].revents) mine->cb(mine->fd, 1, mine->data);
    return 0;
}

/* ── Input ───────────────────────────────────────────────────────────── */
typedef struct { int type, action, key; float x, y; } AInputEvent;
typedef struct { AInputEvent e[256]; int head, tail; ALooper *l; int unhandled; } AInputQueue;
static AInputQueue queue;
void AInputQueue_attachLooper(AInputQueue *q, ALooper *l, int i, void *c, void *d) { (void)i; (void)c; (void)d; pthread_mutex_lock(&lock); q->l = l; pthread_mutex_unlock(&lock); }
void AInputQueue_detachLooper(AInputQueue *q) { pthread_mutex_lock(&lock); q->l = NULL; pthread_mutex_unlock(&lock); }
int AInputQueue_getEvent(AInputQueue *q, AInputEvent **e) { pthread_mutex_lock(&lock); int r = -1; if (q->head != q->tail) { *e = &q->e[q->head++ % 256]; r = 0; } pthread_mutex_unlock(&lock); return r; }
int AInputQueue_preDispatchEvent(AInputQueue *q, AInputEvent *e) { (void)q; (void)e; return 0; }
void AInputQueue_finishEvent(AInputQueue *q, AInputEvent *e, int handled) { if (!handled && e->type == 1) { q->unhandled++; printf("LEFT TO THE SYSTEM: key %d action %d\n", e->key, e->action); fflush(stdout); } }
static void send_event(AInputEvent e) { pthread_mutex_lock(&lock); queue.e[queue.tail++ % 256] = e; if (queue.l) ALooper_wake(queue.l); pthread_mutex_unlock(&lock); }
int AInputEvent_getType(AInputEvent *e) { return e->type; }
int AKeyEvent_getAction(AInputEvent *e) { return e->action; }
int AKeyEvent_getKeyCode(AInputEvent *e) { return e->key; }
int AMotionEvent_getAction(AInputEvent *e) { return e->action; }
size_t AMotionEvent_getPointerCount(AInputEvent *e) { (void)e; return 1; }
int AMotionEvent_getPointerId(AInputEvent *e, size_t i) { (void)e; (void)i; return 0; }
float AMotionEvent_getX(AInputEvent *e, size_t i) { (void)i; return e->x; }
float AMotionEvent_getY(AInputEvent *e, size_t i) { (void)i; return e->y; }
float AMotionEvent_getAxisValue(AInputEvent *e, int a, size_t i) { (void)e; (void)a; (void)i; return 0; }

/* ── Window, EGL and OpenGL ──────────────────────────────────────────── */
static int width = 1080, height = 2400;
static int window_object;
int ANativeWindow_getWidth(void *w) { (void)w; return width; }
int ANativeWindow_getHeight(void *w) { (void)w; return height; }
static uint8_t *texture, *back, *front; static int tw, th, fw, fh;
static int next_id = 1, video_program, program; static const char *sources[64]; static int fragment_of[64];
static const float *vertices; static int frames;
void *eglGetDisplay(void *d) { (void)d; return &window_object; }
unsigned eglInitialize(void *d, int *a, int *b) { (void)d; (void)a; (void)b; return 1; }
unsigned eglTerminate(void *d) { (void)d; return 1; }
unsigned eglChooseConfig(void *d, const int *a, void **o, int s, int *n) { (void)d; (void)a; (void)s; *o = &window_object; *n = 1; return 1; }
void *eglCreateContext(void *d, void *c, void *s, const int *a) { (void)d; (void)c; (void)s; (void)a; return &window_object; }
unsigned eglDestroyContext(void *d, void *c) { (void)d; (void)c; return 1; }
void *eglCreateWindowSurface(void *d, void *c, void *w, const int *a) { (void)d; (void)c; (void)a; CHECK(w); return &window_object; }
unsigned eglDestroySurface(void *d, void *s) { (void)d; (void)s; return 1; }
unsigned eglMakeCurrent(void *d, void *a, void *b, void *c) { (void)d; (void)a; (void)b; (void)c; return 1; }
unsigned eglSwapInterval(void *d, int i) { (void)d; (void)i; return 1; }
int eglGetError(void) { return 0x3000; }
unsigned eglSwapBuffers(void *d, void *s) {
    (void)d; (void)s; pthread_mutex_lock(&lock);
    uint8_t *t = front; front = back; back = t; int a = fw * fh; (void)a; frames++;
    pthread_mutex_unlock(&lock); return 1;
}
unsigned glCreateShader(unsigned k) { (void)k; return next_id++; }
void glShaderSource(unsigned s, int n, const char **src, const int *len) { (void)n; sources[s] = strndup(*src, *len); }
void glCompileShader(unsigned s) { (void)s; }
void glGetShaderiv(unsigned s, unsigned n, int *o) { (void)s; (void)n; *o = 1; }
void glGetShaderInfoLog(unsigned s, int m, int *l, char *b) { (void)s; (void)m; (void)b; *l = 0; }
unsigned glCreateProgram(void) { return next_id++; }
void glAttachShader(unsigned p, unsigned s) { if (strstr(sources[s], "samplerExternalOES")) fragment_of[p] = 1; }
void glBindAttribLocation(unsigned p, unsigned i, const char *n) { (void)p; (void)i; (void)n; }
void glLinkProgram(unsigned p) { if (fragment_of[p]) video_program = p; }
void glGetProgramiv(unsigned p, unsigned n, int *o) { (void)p; (void)n; *o = 1; if (next_id > 50) next_id = 1; }
void glUseProgram(unsigned p) { program = p; }
void glGenTextures(int n, unsigned *o) { (void)n; *o = 1; }
void glBindTexture(unsigned t, unsigned i) { (void)t; (void)i; }
void glTexParameteri(unsigned t, unsigned n, int v) { (void)t; (void)n; (void)v; }
void glTexImage2D(unsigned t, int l, int i, int w, int h, int b, unsigned f, unsigned y, const void *d) {
    (void)t; (void)l; (void)i; (void)b; (void)f; (void)y; tw = w; th = h; texture = realloc(texture, (size_t)w * h * 4); memcpy(texture, d, (size_t)w * h * 4);
}
void glEnableVertexAttribArray(unsigned i) { (void)i; }
void glVertexAttribPointer(unsigned i, int s, unsigned t, unsigned char n, int st, const void *d) { (void)s; (void)t; (void)n; (void)st; if (i == 0) vertices = d; }
void glClearColor(float r, float g, float b, float a) { (void)r; (void)g; (void)b; (void)a; }
void glViewport(int x, int y, int w, int h) {
    (void)x; (void)y; pthread_mutex_lock(&lock);
    if (w != fw || h != fh) { fw = w; fh = h; back = realloc(back, (size_t)w * h * 3); front = realloc(front, (size_t)w * h * 3); }
    pthread_mutex_unlock(&lock);
}
void glClear(unsigned m) { (void)m; memset(back, 0, (size_t)fw * fh * 3); }
void glEnable(unsigned c) { (void)c; }
void glDisable(unsigned c) { (void)c; }
void glBlendFunc(unsigned s, unsigned d) { CHECK(s == 1 && d == 0x0303); }
void glDrawArrays(unsigned m, int f, int n) {
    CHECK(m == 5 && f == 0 && n == 4);
    const float *v = vertices; /* left top u v ... right bottom u v */
    int x0 = (v[0] + 1) / 2 * fw + .5f, y0 = (1 - v[1]) / 2 * fh + .5f, x1 = (v[12] + 1) / 2 * fw + .5f, y1 = (1 - v[13]) / 2 * fh + .5f;
    CHECK(x0 >= 0 && y0 >= 0 && x1 <= fw && y1 <= fh && x0 < x1 && y0 < y1);
    for (int y = y0; y < y1; y++) for (int x = x0; x < x1; x++) {
        uint8_t *o = back + ((size_t)y * fw + x) * 3;
        if (program == video_program) { o[0] = 40; o[1] = 90; o[2] = 140; continue; }
        CHECK(tw == fw && th == fh); /* the UI picture must match the window */
        int u = (v[2] + (v[14] - v[2]) * (x + .5f - x0) / (x1 - x0)) * tw, w = (v[3] + (v[15] - v[3]) * (y + .5f - y0) / (y1 - y0)) * th;
        const uint8_t *p = texture + ((size_t)w * tw + u) * 4;
        for (int c = 0; c < 3; c++) o[c] = p[c] + o[c] * (255 - p[3]) / 255;
    }
}
static void *client_buffer(void *b) { return b; }
static void *create_image(void *d, void *c, unsigned t, void *b, const int *a) { (void)d; (void)c; (void)t; (void)a; return b; }
static unsigned destroy_image(void *d, void *i) { (void)d; (void)i; return 1; }
static void target(unsigned t, void *i) { (void)t; (void)i; }
void *eglGetProcAddress(const char *n) {
    if (strstr(n, "ClientBuffer")) return client_buffer;
    if (strstr(n, "CreateImage")) return create_image;
    if (strstr(n, "DestroyImage")) return destroy_image;
    return target;
}

/* ── Decoder ─────────────────────────────────────────────────────────── */
typedef struct { void *ctx; void (*cb)(void *, void *); } Listener;
typedef struct { int w, h, pending, images; Listener l; } Reader;
typedef struct { Reader *r; int queued; char buf[1 << 20]; } Codec;
int AImageReader_newWithUsage(int w, int h, int f, uint64_t u, int m, Reader **o) { (void)f; (void)u; (void)m; *o = calloc(1, sizeof(Reader)); (*o)->w = w; (*o)->h = h; return 0; }
void AImageReader_delete(Reader *r) { CHECK(r->images == 0); free(r); }
int AImageReader_getWindow(Reader *r, void **o) { *o = r; return 0; }
int AImageReader_setImageListener(Reader *r, Listener *l) { r->l = *l; return 0; }
int AImageReader_acquireLatestImage(Reader *r, Reader ***o) {
    pthread_mutex_lock(&lock); int n = r->pending; r->pending = 0; if (n) r->images++; pthread_mutex_unlock(&lock);
    if (!n) return -30001;
    CHECK(r->images <= 5); *o = malloc(sizeof(Reader *)); **o = r; return 0;
}
void AImage_delete(Reader **i) { pthread_mutex_lock(&lock); (*i)->images--; pthread_mutex_unlock(&lock); free(i); }
int AImage_getCropRect(Reader **i, int *o) { o[0] = o[1] = 0; o[2] = (*i)->w; o[3] = (*i)->h; return 0; }
int AImage_getHardwareBuffer(Reader **i, void **o) { *o = *i; return 0; }
void AHardwareBuffer_describe(Reader *r, unsigned *o) { o[0] = r->w; o[1] = r->h; }
void *AMediaCodec_createDecoderByType(const char *m) { (void)m; return calloc(1, sizeof(Codec)); }
int AMediaCodec_configure(Codec *c, void *f, void *s, void *y, unsigned g) { (void)f; (void)y; (void)g; c->r = s; return 0; }
int AMediaCodec_start(Codec *c) { (void)c; return 0; }
int AMediaCodec_stop(Codec *c) { (void)c; return 0; }
int AMediaCodec_delete(Codec *c) { free(c); return 0; }
ssize_t AMediaCodec_dequeueInputBuffer(Codec *c, int64_t t) { (void)c; (void)t; return 0; }
char *AMediaCodec_getInputBuffer(Codec *c, size_t i, size_t *s) { (void)i; *s = sizeof c->buf; return c->buf; }
int AMediaCodec_queueInputBuffer(Codec *c, size_t i, long o, size_t s, uint64_t t, unsigned f) { (void)i; (void)o; (void)s; (void)t; (void)f; __atomic_add_fetch(&c->queued, 1, __ATOMIC_SEQ_CST); return 0; }
ssize_t AMediaCodec_dequeueOutputBuffer(Codec *c, int *info, int64_t t) { (void)t; if (__atomic_load_n(&c->queued, __ATOMIC_SEQ_CST) > 0) { __atomic_sub_fetch(&c->queued, 1, __ATOMIC_SEQ_CST); info[1] = 1; return 0; } usleep(2000); return -1; }
int AMediaCodec_releaseOutputBuffer(Codec *c, size_t i, _Bool render) { (void)i; if (render) { pthread_mutex_lock(&lock); c->r->pending++; pthread_mutex_unlock(&lock); c->r->l.cb(c->r->l.ctx, c->r); } return 0; }
void *AMediaFormat_new(void) { return malloc(1); }
int AMediaFormat_delete(void *f) { free(f); return 0; }
void AMediaFormat_setString(void *f, const char *n, const char *v) { (void)f; (void)n; (void)v; }
void AMediaFormat_setInt32(void *f, const char *n, int v) { (void)f; (void)n; (void)v; }
void AMediaFormat_setBuffer(void *f, const char *n, const void *d, size_t s) { (void)f; (void)n; (void)d; (void)s; }

/* ── Java ────────────────────────────────────────────────────────────── */
static float density = 2.625, font_scale = 1; static int cut[4], reader_on, api = 28;
typedef struct Obj { char cls[48]; char text[256]; int v[4]; struct Obj *child[64], *place; int n; } Obj;
typedef struct { char name[48], sig[128]; } Id;
typedef union { int i; int64_t j; void *l; } Val;
static int exception, frame_depth, globals; static Obj *container;
static Obj *make(const char *c) { Obj *o = calloc(1, sizeof *o); snprintf(o->cls, sizeof o->cls, "%s", c); return o; }
#define JAVA CHECK(pthread_equal(pthread_self(), ui_thread) && frame_depth > 0 && !exception)
static void *find_class(void *e, const char *n) { (void)e; JAVA; return make(n); }
static void clear(void *e) { (void)e; exception = 0; }
static uint8_t check(void *e) { (void)e; return exception; }
static int push(void *e, int n) { (void)e; (void)n; CHECK(pthread_equal(pthread_self(), ui_thread)); frame_depth++; return 0; }
static void *pop(void *e, void *r) { (void)e; CHECK(!exception && frame_depth > 0); frame_depth--; return r; }
static void *keep(void *e, void *o) { (void)e; JAVA; globals++; return o; }
static void drop_global(void *e, void *o) { (void)e; (void)o; globals--; }
static void *class_of(void *e, void *o) { (void)e; JAVA; CHECK(o); return o; }
static void *method_id(void *e, void *c, const char *n, const char *s) {
    (void)e; (void)c; JAVA;
    if (!strcmp(n, "getDisplayCutout") && api < 28) { exception = 1; return NULL; }
    static const char *known[] = {
        "getWindow()Landroid/view/Window;", "getDecorView()Landroid/view/View;", "setSystemUiVisibility(I)V",
        "getResources()Landroid/content/res/Resources;", "getDisplayMetrics()Landroid/util/DisplayMetrics;",
        "getConfiguration()Landroid/content/res/Configuration;", "getRootWindowInsets()Landroid/view/WindowInsets;",
        "getDisplayCutout()Landroid/view/DisplayCutout;", "getSafeInsetLeft()I", "getSafeInsetTop()I", "getSafeInsetRight()I",
        "getSafeInsetBottom()I", "getSystemService(Ljava/lang/String;)Ljava/lang/Object;", "isTouchExplorationEnabled()Z",
        "<init>(Landroid/content/Context;)V", "<init>(II)V", "<init>(III)V", "setMargins(IIII)V",
        "addContentView(Landroid/view/View;Landroid/view/ViewGroup$LayoutParams;)V", "removeViewAt(I)V", "getChildAt(I)Landroid/view/View;",
        "setContentDescription(Ljava/lang/CharSequence;)V", "setLayoutParams(Landroid/view/ViewGroup$LayoutParams;)V",
        "addView(Landroid/view/View;)V", "announceForAccessibility(Ljava/lang/CharSequence;)V", "sendAccessibilityEvent(I)V"};
    Id *id = calloc(1, sizeof *id); snprintf(id->name, 48, "%s", n); snprintf(id->sig, 128, "%s", s);
    char full[200]; snprintf(full, 200, "%s%s", n, s);
    for (size_t i = 0; i < sizeof known / sizeof *known; i++) if (!strcmp(known[i], full)) return id;
    printf("FAKE ANDROID: no such method %s\n", full); fflush(stdout); abort();
}
static void *call_object(void *e, Obj *o, Id *m, const Val *a) {
    (void)e; JAVA;
    if (!strcmp(m->name, "getChildAt")) { CHECK(a[0].i < o->n); return o->child[a[0].i]; }
    if (!strcmp(m->name, "getSystemService")) CHECK(!strcmp(((Obj *)a[0].l)->text, "accessibility"));
    if (!strcmp(m->name, "getDisplayCutout") && !(cut[0] | cut[1] | cut[2] | cut[3])) return NULL;
    return make(m->name);
}
static uint8_t call_bool(void *e, Obj *o, Id *m, const Val *a) { (void)e; (void)o; (void)m; (void)a; JAVA; return reader_on; }
static int call_int(void *e, Obj *o, Id *m, const Val *a) { (void)e; (void)o; (void)a; JAVA; return cut[strstr(m->name, "Left") ? 0 : strstr(m->name, "Top") ? 1 : strstr(m->name, "Right") ? 2 : 3]; }
static void call_void(void *e, Obj *o, Id *m, const Val *a) {
    (void)e; JAVA;
    if (!strcmp(m->name, "addContentView")) { CHECK(!container); container = a[0].l; }
    else if (!strcmp(m->name, "addView")) { CHECK(o == container); Obj *v = a[0].l; CHECK(v->place); o->child[o->n++] = v; }
    else if (!strcmp(m->name, "removeViewAt")) { CHECK(a[0].i == o->n - 1); o->n--; }
    else if (!strcmp(m->name, "setContentDescription")) strcpy(o->text, ((Obj *)a[0].l)->text);
    else if (!strcmp(m->name, "setLayoutParams")) o->place = a[0].l;
    else if (!strcmp(m->name, "setMargins")) { o->v[2] = a[0].i; o->v[3] = a[1].i; }
    else if (!strcmp(m->name, "announceForAccessibility")) { printf("SAYS %s\n", ((Obj *)a[0].l)->text); fflush(stdout); }
    else if (!strcmp(m->name, "sendAccessibilityEvent")) { if (a[0].i == 0x80) { printf("EXPLORES %s\n", o->text); fflush(stdout); } }
    else CHECK(!strcmp(m->name, "setSystemUiVisibility") && a[0].i == 0x1706);
}
static void *new_object(void *e, Obj *c, Id *m, const Val *a) { (void)e; JAVA; CHECK(!strcmp(m->name, "<init>")); Obj *o = make(c->cls); if (strstr(m->sig, "II")) { o->v[0] = a[0].i; o->v[1] = a[1].i; if (!strcmp(m->sig, "(III)V")) CHECK(a[2].i == 0x33); } return o; }
static void *field_id(void *e, void *c, const char *n, const char *s) { (void)e; (void)c; JAVA; CHECK(!strcmp(s, "F")); return strdup(n); }
static float get_float(void *e, void *o, const char *f) { (void)e; (void)o; JAVA; return !strcmp(f, "density") ? density : font_scale; }
static void *new_string(void *e, const uint16_t *s, int n) { (void)e; JAVA; Obj *o = make("String"); int k = 0; for (int i = 0; i < n && k < 250; i++) { if (s[i] < 0x80) o->text[k++] = s[i]; else if (s[i] < 0x800) { o->text[k++] = 0xc0 | s[i] >> 6; o->text[k++] = 0x80 | (s[i] & 63); } else o->text[k++] = '?'; } return o; }
static void *table[235] = {[6] = find_class, [17] = clear, [19] = push, [20] = pop, [21] = keep, [22] = drop_global, [30] = new_object, [31] = class_of, [33] = method_id, [36] = call_object, [39] = call_bool, [51] = call_int, [63] = call_void, [94] = field_id, [102] = get_float, [163] = new_string, [228] = check};
static void **env = table;

/* ── Activity ────────────────────────────────────────────────────────── */
typedef struct { void (*cb[16])(); } Callbacks;
typedef struct { Callbacks *callbacks; void *vm, *env, *clazz; const char *in, *ex; int sdk; void *instance, *assets; const char *obb; } Activity;
void ANativeActivity_finish(void *a) { (void)a; printf("FINISH\n"); fflush(stdout); }
void ANativeActivity_setWindowFlags(void *a, unsigned add, unsigned rem) { (void)a; (void)rem; printf("KEEP SCREEN ON %d\n", add != 0); fflush(stdout); }
int __system_property_get(const char *n, char *v) { (void)n; strcpy(v, "Fake phone"); return 10; }

static void save(const char *path) {
    pthread_mutex_lock(&lock); FILE *f = fopen(path, "wb"); CHECK(f && front); fprintf(f, "P6 %d %d 255\n", fw, fh); fwrite(front, 3, (size_t)fw * fh, f); fclose(f); pthread_mutex_unlock(&lock);
}

int main(int argc, char **argv) {
    CHECK(argc == 3); /* the app's library, its private directory */
    void *lib = dlopen(argv[1], RTLD_NOW); if (!lib) { puts(dlerror()); return 1; }
    void (*create)(Activity *, void *, size_t) = (void (*)(Activity *, void *, size_t))dlsym(lib, "ANativeActivity_onCreate"); CHECK(create);
    ui_thread = pthread_self(); ALooper_prepare(0);
    Callbacks cb = {0}; Activity a = {.callbacks = &cb, .env = &env, .clazz = make("Activity"), .in = argv[2], .sdk = 28};
    char line[512]; int started = 0, n = 0;
    /* Read bytes one at a time: stdio would hide input from poll(). */
    for (;;) {
        struct pollfd p[3] = {{0, POLLIN, 0}, {mine->wake, POLLIN, 0}, {mine->fd, POLLIN, 0}};
        poll(p, mine->fd >= 0 ? 3 : 2, -1);
        if (mine->fd >= 0 && p[2].revents) mine->cb(mine->fd, 1, mine->data);
        if (!p[0].revents) continue;
        if (read(0, line + n, 1) <= 0) break;
        if (line[n] != '\n') { if (n < 510) n++; continue; }
        line[n] = 0; n = 0;
        char c[32] = "", s[400] = ""; float x = 0, y = 0; int i[4] = {0};
        sscanf(line, "%31s", c);
        if (!strcmp(c, "size")) { /* before start, or turning the phone */
            sscanf(line, "%*s %d %d", &i[0], &i[1]); pthread_mutex_lock(&lock); width = i[0]; height = i[1]; pthread_mutex_unlock(&lock);
            if (started) { cb.cb[14](&a); cb.cb[8](&a, &window_object); }
        } else if (!strcmp(c, "settings")) {
            sscanf(line, "%*s %f %f %d %d %d %d %d", &density, &font_scale, &cut[0], &cut[1], &cut[2], &cut[3], &reader_on);
            if (started) cb.cb[14](&a);
        } else if (!strcmp(c, "api")) sscanf(line, "%*s %d", &api);
        else if (!strcmp(c, "start")) { create(&a, NULL, 0); cb.cb[11](&a, &queue); cb.cb[7](&a, &window_object); ((void (*)(void *, int))cb.cb[6])(&a, 1); started = 1; }
        else if (!strcmp(c, "hide")) cb.cb[10](&a, &window_object);
        else if (!strcmp(c, "show")) cb.cb[7](&a, &window_object);
        else if (!strcmp(c, "down") || !strcmp(c, "move") || !strcmp(c, "up") || !strcmp(c, "hover")) { sscanf(line, "%*s %f %f", &x, &y); send_event((AInputEvent){2, c[0] == 'd' ? 0 : c[0] == 'u' ? 1 : c[0] == 'm' ? 2 : 7, 0, x, y}); }
        else if (!strcmp(c, "tap")) { sscanf(line, "%*s %f %f", &x, &y); send_event((AInputEvent){2, 0, 0, x, y}); send_event((AInputEvent){2, 1, 0, x, y}); }
        else if (!strcmp(c, "key")) { sscanf(line, "%*s %d", &i[0]); send_event((AInputEvent){1, 0, i[0], 0, 0}); send_event((AInputEvent){1, 1, i[0], 0, 0}); }
        else if (!strcmp(c, "shot")) { sscanf(line, "%*s %399s", s); save(s); }
        else if (!strcmp(c, "frames")) { printf("FRAMES %d\n", frames); }
        else if (!strcmp(c, "views")) { for (int k = 0; container && k < container->n; k++) { Obj *v = container->child[k]; printf("VIEW %d %d %d %d %s\n", v->place->v[2], v->place->v[3], v->place->v[0], v->place->v[1], v->text); } }
        else if (!strcmp(c, "quit")) break;
        else { printf("FAKE ANDROID: unknown command %s\n", line); abort(); }
        printf("OK %s\n", c); fflush(stdout);
    }
    cb.cb[12](&a, &queue); cb.cb[10](&a, &window_object); cb.cb[5](&a);
    CHECK(globals == 0 && frame_depth == 0);
    printf("ENDED CLEANLY\n");
    return 0;
}
