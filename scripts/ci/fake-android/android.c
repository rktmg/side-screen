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
typedef struct { int fd; Callback cb; void *data; } Watched;
typedef struct { int wake, n; Watched w[4]; } ALooper;
static __thread ALooper *mine;
ALooper *ALooper_prepare(int o) { (void)o; if (!mine) { mine = calloc(1, sizeof *mine); mine->wake = eventfd(0, EFD_NONBLOCK); } return mine; }
ALooper *ALooper_forThread(void) { return mine; }
void ALooper_acquire(ALooper *l) { (void)l; }
void ALooper_wake(ALooper *l) { uint64_t v = 1; if (write(l->wake, &v, 8) < 0) {} }
int ALooper_addFd(ALooper *l, int fd, int id, int ev, Callback cb, void *d) { (void)ev; CHECK(id == -2 && cb && l->n < 4); l->w[l->n++] = (Watched){fd, cb, d}; return 1; }
int ALooper_removeFd(ALooper *l, int fd) { int i = 0; while (i < l->n && l->w[i].fd != fd) i++; CHECK(i < l->n); l->w[i] = l->w[--l->n]; return 1; }
/* Sleeps until something happens; returns whether `other` has news. */
static int look(int ms, int other) {
    struct pollfd p[6] = {{mine->wake, POLLIN, 0}, {other, POLLIN, 0}}; Watched w[4]; int n = mine->n; memcpy(w, mine->w, sizeof w);
    for (int i = 0; i < n; i++) p[2 + i] = (struct pollfd){w[i].fd, POLLIN, 0};
    poll(p, 2 + n, ms);
    uint64_t v; if (p[0].revents) { if (read(mine->wake, &v, 8) < 0) {} }
    for (int i = 0; i < n; i++) if (p[2 + i].revents) w[i].cb(w[i].fd, 1, w[i].data);
    return p[1].revents;
}
int ALooper_pollOnce(int ms, int *a, int *b, void **c) {
    (void)a; (void)b; (void)c;
    look(ms, -1);
    return 0;
}

/* ── Input ───────────────────────────────────────────────────────────── */
typedef struct { int type, action, key; float x, y; int count, buttons; float x2, y2; } AInputEvent;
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
size_t AMotionEvent_getPointerCount(AInputEvent *e) { return e->count ? e->count : 1; }
int AMotionEvent_getPointerId(AInputEvent *e, size_t i) { (void)e; return (int)i; }
float AMotionEvent_getX(AInputEvent *e, size_t i) { return i ? e->x2 : e->x; }
float AMotionEvent_getY(AInputEvent *e, size_t i) { return i ? e->y2 : e->y; }
int AMotionEvent_getButtonState(AInputEvent *e) { return e->buttons; }
float AMotionEvent_getAxisValue(AInputEvent *e, int a, size_t i) { (void)i; return e->action == 8 && a == 9 ? 1 : 0; }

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
    if (program == video_program) { /* the visible part of the picture, in thousandths */
        static int before[8]; int now[8] = {x0, y0, x1, y1, v[2] * 1000 + .5f, v[3] * 1000 + .5f, v[14] * 1000 + .5f, v[15] * 1000 + .5f};
        if (memcmp(before, now, sizeof now)) { memcpy(before, now, sizeof now); printf("VIDEO at %d %d %d %d shows %d %d %d %d\n", now[0], now[1], now[2], now[3], now[4], now[5], now[6], now[7]); fflush(stdout); }
    }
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

/* ── Symbol lookup ───────────────────────────────────────────────────── */
/* The app finds AMediaCodec_setOnFrameRenderedCallback with dlsym, because a
 * phone whose NDK lacks it must still load the app. This stand-in exports the
 * symbol on every API level, so `dlsym` is wrapped: it logs each lookup of that
 * name ("DLSYM"), and with the command "norendercb" answers NULL for it, as a
 * real NDK without the symbol would. Every other name is looked up as usual. */
static int hide_rendered_callback;
void *dlsym(void *handle, const char *name) {
    static void *(*real)(void *, const char *);
    if (!real) {
        real = (void *(*)(void *, const char *))dlvsym(RTLD_NEXT, "dlsym", "GLIBC_2.34");
        if (!real) real = (void *(*)(void *, const char *))dlvsym(RTLD_NEXT, "dlsym", "GLIBC_2.2.5");
    }
    if (!strcmp(name, "AMediaCodec_setOnFrameRenderedCallback")) {
        printf("DLSYM %s\n", name); fflush(stdout);
        if (hide_rendered_callback) return NULL;
    }
    return real(handle, name);
}

/* ── Decoder ─────────────────────────────────────────────────────────── */
typedef struct { void *ctx; void (*cb)(void *, void *); } Listener;
typedef struct { int w, h, pending, images; Listener l; } Reader;
typedef void OnFrameRendered(void *, void *, int64_t, int64_t);
typedef struct { Reader *r; int queued; uint64_t time; char buf[1 << 20]; OnFrameRendered *rendered_cb; void *rendered_ud; } Codec;
static int api; /* simulated Android API level; set below, read here */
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
/* The longer side that the decoder takes at most, see the command "decoder". */
static int decoder_max = 1 << 20;
int AMediaCodec_configure(Codec *c, void *f, void *s, void *y, unsigned g) { (void)f; (void)y; (void)g; c->r = s; return (c->r->w > c->r->h ? c->r->w : c->r->h) > decoder_max ? -10000 : 0; }
int AMediaCodec_start(Codec *c) { (void)c; return 0; }
int AMediaCodec_stop(Codec *c) { (void)c; return 0; }
int AMediaCodec_delete(Codec *c) { free(c); return 0; }
ssize_t AMediaCodec_dequeueInputBuffer(Codec *c, int64_t t) { (void)c; (void)t; return 0; }
char *AMediaCodec_getInputBuffer(Codec *c, size_t i, size_t *s) { (void)i; *s = sizeof c->buf; return c->buf; }
int AMediaCodec_queueInputBuffer(Codec *c, size_t i, long o, size_t s, uint64_t t, unsigned f) { (void)i; (void)o; (void)s; (void)f; c->time = t; __atomic_add_fetch(&c->queued, 1, __ATOMIC_SEQ_CST); return 0; }
ssize_t AMediaCodec_dequeueOutputBuffer(Codec *c, int *info, int64_t t) { (void)t; if (__atomic_load_n(&c->queued, __ATOMIC_SEQ_CST) > 0) { __atomic_sub_fetch(&c->queued, 1, __ATOMIC_SEQ_CST); info[1] = 1; memcpy(info + 2, &c->time, sizeof c->time); return 0; } usleep(2000); return -1; }
int AMediaCodec_releaseOutputBuffer(Codec *c, size_t i, _Bool render) {
    (void)i;
    if (render) {
        pthread_mutex_lock(&lock); c->r->pending++; pthread_mutex_unlock(&lock); c->r->l.cb(c->r->l.ctx, c->r);
        /* Real presentation confirmation exists only from API 33 on; a decoder
         * that never asked for it (older app, or the symbol genuinely missing
         * on a real API 28 device) gets none, same as production. */
        if (c->rendered_cb && api >= 33) c->rendered_cb(c, c->rendered_ud, (int64_t)c->time, 0);
    }
    return 0;
}
/* Added to the NDK in API 33. Present here so a 33+ decoder can ask for it;
 * an API-28 app must never call it, since a real API-28 `libmediandk.so`
 * would not export the symbol at all and `dlsym` would find nothing. */
int AMediaCodec_setOnFrameRenderedCallback(Codec *c, OnFrameRendered *cb, void *ud) {
    if (api < 33) return -2 /* AMEDIA_ERROR_UNSUPPORTED */;
    printf(cb ? "RENDERED CALLBACK set\n" : "RENDERED CALLBACK cleared\n"); fflush(stdout);
    c->rendered_cb = cb; c->rendered_ud = ud; return 0;
}
void *AMediaFormat_new(void) { return malloc(1); }
int AMediaFormat_delete(void *f) { free(f); return 0; }
void AMediaFormat_setString(void *f, const char *n, const char *v) { (void)f; (void)n; (void)v; }
void AMediaFormat_setInt32(void *f, const char *n, int v) { (void)f; (void)n; (void)v; }
void AMediaFormat_setBuffer(void *f, const char *n, const void *d, size_t s) { (void)f; (void)n; (void)d; (void)s; }

/* ── Sound ───────────────────────────────────────────────────────────── */
/* An output that takes sound as fast as a real one plays it, and says what it
 * was given: when it is opened and closed, and how loud that was. */
typedef struct { int64_t written; int level; } Sound;
int AAudio_createStreamBuilder(void **o) { *o = malloc(1); return 0; }
void AAudioStreamBuilder_setFormat(void *b, int v) { (void)b; CHECK(v == 1); }
void AAudioStreamBuilder_setSampleRate(void *b, int v) { (void)b; CHECK(v == 48000); }
void AAudioStreamBuilder_setChannelCount(void *b, int v) { (void)b; CHECK(v == 2); }
void AAudioStreamBuilder_setPerformanceMode(void *b, int v) { (void)b; (void)v; }
int AAudioStreamBuilder_openStream(void *b, Sound **o) { (void)b; *o = calloc(1, sizeof(Sound)); (*o)->level = -1; printf("SOUND open\n"); fflush(stdout); return 0; }
int AAudioStreamBuilder_delete(void *b) { free(b); return 0; }
int AAudioStream_getSampleRate(Sound *s) { (void)s; return 48000; }
int AAudioStream_getChannelCount(Sound *s) { (void)s; return 2; }
int AAudioStream_requestStart(Sound *s) { (void)s; return 0; }
int AAudioStream_requestStop(Sound *s) { (void)s; return 0; }
int AAudioStream_close(Sound *s) { printf("SOUND closed\n"); fflush(stdout); free(s); return 0; }
int AAudioStream_write(Sound *s, const int16_t *samples, int frames, int64_t timeout) {
    (void)timeout;
    int level = 0;
    for (int i = 0; i < frames * 2; i++) { int v = abs(samples[i]); if (v > level) level = v; }
    /* The test Mac's sound is one loudness, so each change is worth a line. */
    if (level != s->level) { s->level = level; printf("SOUND level %d\n", level); fflush(stdout); }
    usleep(frames * 1000000LL / 48000);
    s->written += frames;
    return frames;
}
int64_t AAudioStream_getFramesWritten(Sound *s) { return s->written; }
int64_t AAudioStream_getFramesRead(Sound *s) { return s->written > 960 ? s->written - 960 : 0; }

/* ── Java ────────────────────────────────────────────────────────────── */
/* The flags of the app's window, which Android 9 and 10 also change:
 * DisplayContent.updateSystemUiVisibility and View.updateLocalSystemUiVisibility. */
enum { CLEARABLE = 1 | 2 | 4 };
static int bar_flags, bar_wishes, bar_looks; static char bars[16] = "allow";
static void set_bars(int flags) {
    if (flags == bar_flags) return; /* View ignores what it already knows */
    if ((flags ^ bar_flags) & 2) printf("NAVIGATION BAR %s\n", flags & 2 ? "hidden" : "shown");
    bar_flags = flags; fflush(stdout);
}
static float density = 2.625, font_scale = 1; static int cut[4], reader_on, api = 28;
static int debugging = 1, plugged = 2; /* 2: BATTERY_PLUGGED_USB; -1: Android does not say */
typedef struct Obj { char cls[80]; char text[1024]; int v[4]; struct Obj *child[64], *place; int n; uint8_t bytes[512]; } Obj;
typedef struct { char name[48], sig[160]; } Id;
typedef union { int i; int64_t j; void *l; } Val;
static __thread const char *exception; static __thread Obj *thrown; static __thread int frame_depth, attached; static int globals; static Obj *container;
static Obj *make(const char *c) { Obj *o = calloc(1, sizeof *o); snprintf(o->cls, sizeof o->cls, "%s", c); return o; }
#define HAS_JAVA (pthread_equal(pthread_self(), ui_thread) || attached)
#define JAVA CHECK(HAS_JAVA && frame_depth > 0 && !exception)
static void *throw(const char *c) { exception = c; return NULL; }
static void *occurred(void *e) { (void)e; CHECK(exception); return thrown = make(exception); }
static uint8_t instance_of(void *e, Obj *o, Obj *c) { (void)e; JAVA; return !strcmp(o->cls, c->cls); }
static void *find_class(void *e, const char *n) { (void)e; JAVA; return make(n); }
static void clear(void *e) { (void)e; exception = NULL; }
static uint8_t check(void *e) { (void)e; return exception != NULL; }
static int push(void *e, int n) { (void)e; (void)n; CHECK(HAS_JAVA); frame_depth++; return 0; }
static void *pop(void *e, void *r) { (void)e; CHECK(!exception && frame_depth > 0); frame_depth--; return r; }
static void *keep(void *e, void *o) { (void)e; JAVA; globals++; return o; }
static void drop_global(void *e, void *o) { (void)e; (void)o; globals--; }
static void *class_of(void *e, void *o) { (void)e; JAVA; CHECK(o); return o; }
static void *method_id(void *e, void *c, const char *n, const char *s) {
    (void)e; (void)c; JAVA;
    static const char *known[] = {
        "getWindow()Landroid/view/Window;", "getDecorView()Landroid/view/View;", "setSystemUiVisibility(I)V", "getSystemUiVisibility()I",
        "getResources()Landroid/content/res/Resources;", "getDisplayMetrics()Landroid/util/DisplayMetrics;",
        "getConfiguration()Landroid/content/res/Configuration;", "getRootWindowInsets()Landroid/view/WindowInsets;",
        "getDisplayCutout()Landroid/view/DisplayCutout;", "getSafeInsetLeft()I", "getSafeInsetTop()I", "getSafeInsetRight()I",
        "getSafeInsetBottom()I", "getSystemService(Ljava/lang/String;)Ljava/lang/Object;", "isTouchExplorationEnabled()Z",
        "<init>(Landroid/content/Context;)V", "<init>(II)V", "<init>(III)V", "setMargins(IIII)V",
        "addContentView(Landroid/view/View;Landroid/view/ViewGroup$LayoutParams;)V", "removeViewAt(I)V", "getChildAt(I)Landroid/view/View;",
        "setContentDescription(Ljava/lang/CharSequence;)V", "setLayoutParams(Landroid/view/ViewGroup$LayoutParams;)V",
        "addView(Landroid/view/View;)V", "announceForAccessibility(Ljava/lang/CharSequence;)V", "sendAccessibilityEvent(I)V",
        "getContentResolver()Landroid/content/ContentResolver;", "getInt(Landroid/content/ContentResolver;Ljava/lang/String;I)I",
        "<init>(Ljava/lang/String;)V", "getIntExtra(Ljava/lang/String;I)I",
        "registerReceiver(Landroid/content/BroadcastReceiver;Landroid/content/IntentFilter;)Landroid/content/Intent;",
        "setRequestedOrientation(I)V", "getNoBackupFilesDir()Ljava/io/File;", "getAbsolutePath()Ljava/lang/String;",
        "getInstance(Ljava/lang/String;)Ljava/security/KeyStore;", "load(Ljava/security/KeyStore$LoadStoreParameter;)V",
        "getKey(Ljava/lang/String;[C)Ljava/security/Key;", "getInstance(Ljava/lang/String;)Ljavax/crypto/Cipher;",
        "init(ILjava/security/Key;)V", "init(ILjava/security/Key;Ljava/security/spec/AlgorithmParameterSpec;)V",
        "getIV()[B", "updateAAD([B)V", "doFinal([B)[B", "<init>(I[B)V", "<init>(Ljava/lang/String;I)V",
        "setBlockModes([Ljava/lang/String;)Landroid/security/keystore/KeyGenParameterSpec$Builder;",
        "setEncryptionPaddings([Ljava/lang/String;)Landroid/security/keystore/KeyGenParameterSpec$Builder;",
        "setKeySize(I)Landroid/security/keystore/KeyGenParameterSpec$Builder;", "build()Landroid/security/keystore/KeyGenParameterSpec;",
        "getInstance(Ljava/lang/String;Ljava/lang/String;)Ljavax/crypto/KeyGenerator;",
        "init(Ljava/security/spec/AlgorithmParameterSpec;)V", "generateKey()Ljavax/crypto/SecretKey;"};
    Id *id = calloc(1, sizeof *id); snprintf(id->name, 48, "%s", n); snprintf(id->sig, 160, "%s", s);
    char full[240]; snprintf(full, 240, "%s%s", n, s);
    for (size_t i = 0; i < sizeof known / sizeof *known; i++) if (!strcmp(known[i], full)) return id;
    printf("FAKE ANDROID: no such method %s\n", full); fflush(stdout); abort();
}
/* The Keystore: its key is a file outside the app's directory. The cipher is a
 * toy that only behaves like AES-GCM: another key or a changed byte fails. */
static char private_dir[200], key_file[320]; static char keystore[16] = "ok";
static uint64_t mix(uint64_t h, const uint8_t *d, int n) { for (int i = 0; i < n; i++) h = (h ^ d[i]) * 0x100000001b3; return h ^ h >> 29; }
static void toy(Obj *c, const uint8_t *in, uint8_t *out, int n) {
    for (int i = 0; i < n; i++) { uint8_t k = i; out[i] = in[i] ^ mix(mix(mix(1, c->bytes, 32), c->bytes + 32, 12), &k, 1) >> 24; }
}
static void toy_tag(Obj *c, const uint8_t *plain, int n, uint8_t *tag) {
    for (uint8_t k = 0; k < 2; k++) { uint64_t t = mix(mix(mix(2 + k, c->bytes, 44), (uint8_t *)c->text, strlen(c->text)), plain, n); memcpy(tag + 8 * k, &t, 8); }
}
static Obj *read_key(void) { FILE *f = fopen(key_file, "rb"); if (!f) return NULL; Obj *k = make("Key"); CHECK(fread(k->bytes, 1, 32, f) == 32); fclose(f); return k; }
static void *crypto(Obj *o, Id *m, const Val *a) {
    const char *n = m->name;
    CHECK(!pthread_equal(pthread_self(), ui_thread)); /* secure hardware is slow */
    if (!strcmp(n, "getNoBackupFilesDir")) return make("File");
    if (!strcmp(n, "getAbsolutePath")) { Obj *t = make("String"); snprintf(t->text, 256, "%s/no_backup", private_dir); return t; }
    if (!strcmp(n, "getInstance")) {
        const char *x = ((Obj *)a[0].l)->text;
        if (strstr(m->sig, "Cipher;")) { CHECK(!strcmp(x, "AES/GCM/NoPadding")); return make("Cipher"); }
        if (!strcmp(keystore, "none")) return throw("java/security/KeyStoreException");
        if (strstr(m->sig, "KeyStore;")) { CHECK(!strcmp(x, "AndroidKeyStore")); return make("KeyStore"); }
        CHECK(!strcmp(x, "AES") && !strcmp(((Obj *)a[1].l)->text, "AndroidKeyStore")); return make("KeyGenerator");
    }
    if (!strcmp(n, "getKey")) {
        CHECK(o->v[0] == 1 && !strcmp(((Obj *)a[0].l)->text, "sidescreen-identity"));
        return !strcmp(keystore, "locked") ? throw("java/security/UnrecoverableKeyException") : read_key();
    }
    if (!strcmp(n, "setBlockModes")) { CHECK(!strcmp(((Obj *)a[0].l)->text, "GCM")); o->v[1] = 1; return o; }
    if (!strcmp(n, "setEncryptionPaddings")) { CHECK(!strcmp(((Obj *)a[0].l)->text, "NoPadding")); o->v[2] = 1; return o; }
    if (!strcmp(n, "setKeySize")) { CHECK(a[0].i == 256); o->v[3] = 1; return o; }
    if (!strcmp(n, "build")) { CHECK(o->v[0] == 3 && o->v[1] && o->v[2] && o->v[3]); return make("Spec"); }
    if (!strcmp(n, "generateKey")) {
        CHECK(!strcmp(o->cls, "KeyGenerator") && o->v[0] == 1 && (access(key_file, F_OK) || !strcmp(keystore, "invalid"))); strcpy(keystore, "ok");
        uint8_t k[32]; FILE *r = fopen("/dev/urandom", "rb"); CHECK(fread(k, 1, 32, r) == 32); fclose(r);
        FILE *f = fopen(key_file, "wb"); CHECK(f); fwrite(k, 1, 32, f); fclose(f); return read_key();
    }
    if (!strcmp(n, "getIV")) { CHECK(o->v[0] == 1); Obj *b = make("[B"); b->n = 12; memcpy(b->bytes, o->bytes + 32, 12); return b; }
    if (!strcmp(n, "doFinal")) {
        Obj *in = a[0].l, *out = make("[B"); CHECK(o->text[0]); /* bound to its purpose */
        if (o->v[0] == 1) { out->n = in->n + 16; toy(o, in->bytes, out->bytes, in->n); toy_tag(o, in->bytes, in->n, out->bytes + in->n); return out; }
        uint8_t tag[16]; if (in->n < 16) return throw("javax/crypto/AEADBadTagException");
        out->n = in->n - 16; toy(o, in->bytes, out->bytes, out->n); toy_tag(o, out->bytes, out->n, tag);
        return memcmp(tag, in->bytes + out->n, 16) ? throw("javax/crypto/AEADBadTagException") : out;
    }
    return NULL;
}
static int is_crypto(const Id *m) {
    static const char *names[] = {"getNoBackupFilesDir", "getAbsolutePath", "getInstance", "getKey", "setBlockModes", "setEncryptionPaddings", "setKeySize", "build", "generateKey", "getIV", "doFinal"};
    for (size_t i = 0; i < sizeof names / sizeof *names; i++) if (!strcmp(names[i], m->name)) return 1;
    return 0;
}
static void *call_object(void *e, Obj *o, Id *m, const Val *a) {
    (void)e; JAVA;
    if (is_crypto(m)) return crypto(o, m, a);
    if (!strcmp(m->name, "getChildAt")) { CHECK(a[0].i < o->n); return o->child[a[0].i]; }
    if (!strcmp(m->name, "getSystemService")) CHECK(!strcmp(((Obj *)a[0].l)->text, "accessibility"));
    if (!strcmp(m->name, "getDisplayCutout") && !(cut[0] | cut[1] | cut[2] | cut[3])) return NULL;
    if (!strcmp(m->name, "registerReceiver")) { CHECK(!a[0].l && !strcmp(((Obj *)a[1].l)->text, "android.intent.action.BATTERY_CHANGED")); return plugged < 0 ? NULL : make("Intent"); }
    return make(m->name);
}
static int call_static_int(void *e, Obj *c, Id *m, const Val *a) {
    (void)e; JAVA; CHECK(!strcmp(c->cls, "android/provider/Settings$Global") && !strcmp(m->name, "getInt") && a[0].l && !strcmp(((Obj *)a[1].l)->text, "adb_enabled"));
    return debugging < 0 ? a[2].i : debugging;
}
static uint8_t call_bool(void *e, Obj *o, Id *m, const Val *a) { (void)e; (void)o; (void)m; (void)a; JAVA; return reader_on; }
static int call_int(void *e, Obj *o, Id *m, const Val *a) { (void)e; (void)o; (void)a; JAVA; if (!strcmp(m->name, "getSystemUiVisibility")) { bar_looks++; return bar_flags; } if (!strcmp(m->name, "getIntExtra")) { CHECK(!strcmp(((Obj *)a[0].l)->text, "plugged")); return plugged; } return cut[strstr(m->name, "Left") ? 0 : strstr(m->name, "Top") ? 1 : strstr(m->name, "Right") ? 2 : 3]; }
static void call_void(void *e, Obj *o, Id *m, const Val *a) {
    (void)e; JAVA;
    if (!strcmp(m->name, "setSystemUiVisibility")) {
        CHECK(!strcmp(o->cls, "getDecorView")); bar_wishes++;
        if (!strcmp(bars, "broken")) { throw("java/lang/IllegalStateException"); return; }
        set_bars(a[0].i); if (!strcmp(bars, "insist")) set_bars(bar_flags & ~CLEARABLE);
        return;
    }
    if (!strcmp(m->name, "setRequestedOrientation")) {
        CHECK(!strcmp(o->cls, "Activity") && (a[0].i == 6 || a[0].i == 7 || a[0].i == 10));
        /* Android then turns the window, if it is not that way already. */
        printf("ORIENTATION %d\n", a[0].i); fflush(stdout); return;
    }
    if (!strcmp(m->name, "load")) { CHECK(!a[0].l); o->v[0] = 1; return; }
    if (!strcmp(m->name, "updateAAD")) { Obj *b = a[0].l; CHECK(b->n > 0 && b->n < 200); memcpy(o->text, b->bytes, b->n); return; }
    if (!strcmp(m->name, "init") && !strcmp(o->cls, "KeyGenerator")) { CHECK(!strcmp(((Obj *)a[0].l)->cls, "Spec")); o->v[0] = 1; return; }
    if (!strcmp(m->name, "init")) {
        Obj *key = a[1].l; CHECK(!strcmp(o->cls, "Cipher") && !strcmp(key->cls, "Key")); o->v[0] = a[0].i;
        if (!strcmp(keystore, "invalid")) { throw("android/security/keystore/KeyPermanentlyInvalidatedException"); return; }
        memcpy(o->bytes, key->bytes, 32);
        if (a[0].i == 1) { CHECK(!strchr(m->sig + 1, 'A') || !strstr(m->sig, "AlgorithmParameterSpec")); FILE *f = fopen("/dev/urandom", "rb"); CHECK(fread(o->bytes + 32, 1, 12, f) == 12); fclose(f); }
        else { Obj *iv = a[2].l; CHECK(a[0].i == 2 && iv->v[0] == 128); if (iv->n != 12) { throw("java/security/InvalidAlgorithmParameterException"); return; } memcpy(o->bytes + 32, iv->bytes, 12); }
        return;
    }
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
static void *new_object(void *e, Obj *c, Id *m, const Val *a) { (void)e; JAVA; CHECK(!strcmp(m->name, "<init>")); Obj *o = make(c->cls);
    if (!strcmp(m->sig, "(I[B)V")) { Obj *b = a[1].l; o->v[0] = a[0].i; o->n = b->n; memcpy(o->bytes, b->bytes, b->n); return o; }
    if (!strcmp(m->sig, "(Ljava/lang/String;I)V")) { CHECK(!strcmp(((Obj *)a[0].l)->text, "sidescreen-identity")); o->v[0] = a[1].i; return o; }
    if (!strcmp(m->sig, "(Ljava/lang/String;)V")) { CHECK(!strcmp(c->cls, "android/content/IntentFilter")); strcpy(o->text, ((Obj *)a[0].l)->text); return o; }
    if (strstr(m->sig, "II")) { o->v[0] = a[0].i; o->v[1] = a[1].i; if (!strcmp(m->sig, "(III)V")) CHECK(a[2].i == 0x33); } return o; }
static void *field_id(void *e, void *c, const char *n, const char *s) { (void)e; (void)c; JAVA; CHECK(!strcmp(s, "F")); return strdup(n); }
static float get_float(void *e, void *o, const char *f) { (void)e; (void)o; JAVA; return !strcmp(f, "density") ? density : font_scale; }
static void *new_string(void *e, const uint16_t *s, int n) { (void)e; JAVA; Obj *o = make("String"); int k = 0; for (int i = 0; i < n && k < 1000; i++) { if (s[i] < 0x80) o->text[k++] = s[i]; else if (s[i] < 0x800) { o->text[k++] = 0xc0 | s[i] >> 6; o->text[k++] = 0x80 | (s[i] & 63); } else o->text[k++] = '?'; } return o; }
static int length(void *e, Obj *s) { (void)e; JAVA; return strlen(s->text); }
static void read_text(void *e, Obj *s, int at, int n, char *out) { (void)e; JAVA; CHECK(at == 0); memcpy(out, s->text, n); out[n] = 0; }
static int array_length(void *e, Obj *a) { (void)e; JAVA; CHECK(!strcmp(a->cls, "[B")); return a->n; }
static void *new_array(void *e, int n, Obj *c, Obj *first) { (void)e; JAVA; CHECK(n == 1 && !strcmp(c->cls, "java/lang/String")); return first; }
static void *new_bytes(void *e, int n) { (void)e; JAVA; CHECK(n >= 0 && n <= 512); Obj *o = make("[B"); o->n = n; return o; }
static void get_bytes(void *e, Obj *a, int at, int n, uint8_t *out) { (void)e; JAVA; CHECK(at == 0 && n == a->n); memcpy(out, a->bytes, n); }
static void set_bytes(void *e, Obj *a, int at, int n, const uint8_t *in) { (void)e; JAVA; CHECK(at == 0 && n == a->n); memcpy(a->bytes, in, n); }
static void *table[235] = {[15] = occurred, [32] = instance_of, [113] = method_id, [116] = call_object, [131] = call_static_int, [164] = length, [168] = length, [171] = array_length,
    [172] = new_array, [176] = new_bytes, [200] = get_bytes, [208] = set_bytes, [221] = read_text, [6] = find_class, [17] = clear, [19] = push, [20] = pop, [21] = keep, [22] = drop_global, [30] = new_object, [31] = class_of, [33] = method_id, [36] = call_object, [39] = call_bool, [51] = call_int, [63] = call_void, [94] = field_id, [102] = get_float, [163] = new_string, [228] = check};
static void **env = table;
static int attach(void *vm, void ***out, void *args) { (void)vm; (void)args; CHECK(!HAS_JAVA); attached = 1; *out = (void **)&env; return 0; }
static int detach(void *vm) { (void)vm; CHECK(attached && frame_depth == 0 && !exception); attached = 0; return 0; }
static void *vm_table[8] = {[4] = attach, [5] = detach};
static void **vm = vm_table;

/* ── Activity ────────────────────────────────────────────────────────── */
/* ANativeActivityCallbacks, with the types and the order of the NDK. */
typedef struct Activity Activity;
typedef void OnActivity(Activity *);
typedef void OnWindow(Activity *, void *);
typedef void OnQueue(Activity *, AInputQueue *);
typedef struct {
    OnActivity *start, *resume; void *(*save_state)(Activity *, size_t *); OnActivity *pause, *stop, *destroy;
    void (*focus)(Activity *, int); OnWindow *window_created, *window_resized, *window_redraw, *window_destroyed;
    OnQueue *queue_created, *queue_destroyed; void (*content_rect)(Activity *, const void *); OnActivity *configuration, *low_memory;
} Callbacks;
_Static_assert(sizeof(Callbacks) == 16 * sizeof(void *), "the NDK has 16 callbacks");
struct Activity { Callbacks *callbacks; void *vm, *env, *clazz; const char *in, *ex; int sdk; void *instance, *assets; const char *obb; };
void ANativeActivity_finish(void *a) { (void)a; printf("FINISH\n"); fflush(stdout); }
void ANativeActivity_setWindowFlags(void *a, unsigned add, unsigned rem) { (void)a; (void)rem; printf("KEEP SCREEN ON %d\n", add != 0); fflush(stdout); }
int __system_property_get(const char *n, char *v) {
    if (!strcmp(n, "ro.product.model")) return sprintf(v, "Fake phone");
    if (!strcmp(n, "ro.build.fingerprint")) return sprintf(v, "fake/phone:%d", api);
    if (!strcmp(n, "ro.build.version.release")) return sprintf(v, "%d", api == 28 ? 9 : api == 29 ? 10 : api == 32 ? 12 : api == 33 ? 13 : 15);
    CHECK(!strcmp(n, "ro.build.version.sdk")); return sprintf(v, "%d", api);
}

/* Before the app has drawn anything, a picture without pixels: the test waits for the right one, and fails if it never comes. */
static void save(const char *path) {
    pthread_mutex_lock(&lock); FILE *f = fopen(path, "wb"); CHECK(f); int w = front ? fw : 0, h = front ? fh : 0;
    fprintf(f, "P6 %d %d 255\n", w, h); if (front) fwrite(front, 3, (size_t)w * h, f); fclose(f); pthread_mutex_unlock(&lock);
}

int main(int argc, char **argv) {
    CHECK(argc == 3); /* the app's library, its private directory */
    void *lib = dlopen(argv[1], RTLD_NOW); if (!lib) { puts(dlerror()); return 1; }
    void (*create)(Activity *, void *, size_t) = (void (*)(Activity *, void *, size_t))dlsym(lib, "ANativeActivity_onCreate"); CHECK(create);
    ui_thread = pthread_self(); ALooper_prepare(0);
    Callbacks cb = {0}; Activity a = {.callbacks = &cb, .vm = &vm, .env = &env, .clazz = make("Activity"), .sdk = 28};
    static char files[320]; CHECK(strlen(argv[2]) < 200); strcpy(private_dir, argv[2]); snprintf(files, 320, "%s/files", argv[2]); snprintf(key_file, 320, "%s.keystore", argv[2]); a.in = files;
    char line[512]; int started = 0, n = 0;
    /* Read bytes one at a time: stdio would hide input from poll(). */
    for (;;) {
        if (!look(-1, 0)) continue;
        if (read(0, line + n, 1) <= 0) break;
        if (line[n] != '\n') { if (n < 510) n++; continue; }
        line[n] = 0; n = 0;
        char c[32] = "", s[400] = ""; float x = 0, y = 0; int i[4] = {0};
        sscanf(line, "%31s", c);
        if (!strcmp(c, "size")) { /* before start, or turning the phone */
            sscanf(line, "%*s %d %d", &i[0], &i[1]); pthread_mutex_lock(&lock); width = i[0]; height = i[1]; pthread_mutex_unlock(&lock);
            if (started) { cb.configuration(&a); cb.window_resized(&a, &window_object); }
        } else if (!strcmp(c, "settings")) {
            sscanf(line, "%*s %f %f %d %d %d %d %d", &density, &font_scale, &cut[0], &cut[1], &cut[2], &cut[3], &reader_on);
            if (started) cb.configuration(&a);
        } else if (!strcmp(c, "api")) { sscanf(line, "%*s %d", &api); CHECK(api == 28 || api == 29 || api == 32 || api == 33 || api == 35); }
        else if (!strcmp(c, "decoder")) sscanf(line, "%*s %d", &decoder_max);
        else if (!strcmp(c, "norendercb")) hide_rendered_callback = 1;
        else if (!strcmp(c, "usb")) sscanf(line, "%*s %d %d", &debugging, &plugged);
        else if (!strcmp(c, "keystore")) sscanf(line, "%*s %15s", keystore);
        else if (!strcmp(c, "start")) { a.sdk = api; create(&a, NULL, 0); if (cb.resume) cb.resume(&a); cb.queue_created(&a, &queue); cb.window_created(&a, &window_object); cb.focus(&a, 1); started = 1; }
        else if (!strcmp(c, "hide")) { if (cb.pause) cb.pause(&a); cb.focus(&a, 0); set_bars(bar_flags & ~CLEARABLE); /* home shows them */ cb.window_destroyed(&a, &window_object); }
        else if (!strcmp(c, "show")) { if (cb.resume) cb.resume(&a); cb.window_created(&a, &window_object); cb.focus(&a, 1); }
        else if (!strcmp(c, "resume")) { if (cb.resume) cb.resume(&a); }
        else if (!strcmp(c, "pause")) { if (cb.pause) cb.pause(&a); }
        else if (!strcmp(c, "focus")) { sscanf(line, "%*s %d", &i[0]); cb.focus(&a, i[0]); }
        else if (!strcmp(c, "bars")) { /* take: once; insist: always; broken: Java throws; allow; or just look */
            sscanf(line, "%*s %399s", s);
            if (!strcmp(s, "take")) set_bars(bar_flags & ~CLEARABLE);
            else if (s[0]) { CHECK(strlen(s) < sizeof bars); strcpy(bars, s); }
            printf("BARS flags %d wishes %d looks %d\n", bar_flags, bar_wishes, bar_looks);
        }
        else if (!strcmp(c, "down") || !strcmp(c, "move") || !strcmp(c, "up") || !strcmp(c, "hover") || !strcmp(c, "scroll")) { sscanf(line, "%*s %f %f", &x, &y); send_event((AInputEvent){2, c[0] == 'd' ? 0 : c[0] == 'u' ? 1 : c[0] == 'm' ? 2 : c[0] == 's' ? 8 : 7, 0, x, y}); }
        else if (!strcmp(c, "rightclick")) { sscanf(line, "%*s %f %f", &x, &y); send_event((AInputEvent){2, 0, 0, x, y, 1, 2}); send_event((AInputEvent){2, 1, 0, x, y}); }
        else if (!strcmp(c, "twofingers")) { /* x y, and how far both go down */
            float by = 0; sscanf(line, "%*s %f %f %f", &x, &y, &by);
            send_event((AInputEvent){2, 0, 0, x, y});
            send_event((AInputEvent){2, 0x105, 0, x, y, 2, 0, x + 120, y});
            if (by) for (int k = 1; k <= 4; k++) send_event((AInputEvent){2, 2, 0, x, y + by * k / 4, 2, 0, x + 120, y + by * k / 4});
            send_event((AInputEvent){2, 0x106, 0, x, y + by, 2, 0, x + 120, y + by});
            send_event((AInputEvent){2, 1, 0, x, y + by});
        }
        else if (!strcmp(c, "tap")) { sscanf(line, "%*s %f %f", &x, &y); send_event((AInputEvent){2, 0, 0, x, y}); send_event((AInputEvent){2, 1, 0, x, y}); }
        else if (!strcmp(c, "key")) { sscanf(line, "%*s %d", &i[0]); send_event((AInputEvent){1, 0, i[0], 0, 0}); send_event((AInputEvent){1, 1, i[0], 0, 0}); }
        else if (!strcmp(c, "shot")) { sscanf(line, "%*s %399s", s); save(s); }
        else if (!strcmp(c, "frames")) { printf("FRAMES %d\n", frames); }
        else if (!strcmp(c, "views")) { for (int k = 0; container && k < container->n; k++) { Obj *v = container->child[k]; printf("VIEW %d %d %d %d %s\n", v->place->v[2], v->place->v[3], v->place->v[0], v->place->v[1], v->text); } }
        else if (!strcmp(c, "quit")) break;
        else { printf("FAKE ANDROID: unknown command %s\n", line); abort(); }
        printf("OK %s\n", c); fflush(stdout);
    }
    cb.queue_destroyed(&a, &queue); cb.window_destroyed(&a, &window_object); cb.destroy(&a);
    CHECK(globals == 0 && frame_depth == 0);
    printf("ENDED CLEANLY\n");
    return 0;
}
