/*
 * gltri: draws a triangle with OpenGL ES 2 on the Mali-T860 through Mesa
 * Panfrost and rk3399-gpud's render node, then checks pixels read back.
 *
 *   gltri [render node]   (default /scheme/mali/render)
 *
 * EGL on GBM with a surfaceless context; the triangle goes into a 64x64
 * RGBA8 renderbuffer. Exit status 0 when the pixels inside the triangle are
 * red and the corners keep the blue clear color.
 */
#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <GLES2/gl2.h>
#include <GLES2/gl2ext.h>
#include <fcntl.h>
#include <gbm.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#define W 64
#define H 64

static double now(void)
{
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return ts.tv_sec + ts.tv_nsec / 1e9;
}

static int fail(const char *what)
{
    printf("FAIL: %s (EGL error 0x%x, GL error 0x%x)\n", what, eglGetError(), glGetError());
    return 1;
}

static GLuint shader(GLenum type, const char *src)
{
    GLuint s = glCreateShader(type);
    glShaderSource(s, 1, &src, NULL);
    glCompileShader(s);
    GLint ok = 0;
    glGetShaderiv(s, GL_COMPILE_STATUS, &ok);
    if (!ok) {
        char log[512];
        glGetShaderInfoLog(s, sizeof(log), NULL, log);
        printf("shader: %s\n", log);
        return 0;
    }
    return s;
}

int main(int argc, char **argv)
{
    const char *node = argc > 1 ? argv[1] : "/scheme/mali/render";
    double t0 = now();
    int fd = open(node, O_RDWR);
    if (fd < 0) {
        perror(node);
        return 1;
    }
    struct gbm_device *gbm = gbm_create_device(fd);
    if (!gbm)
        return fail("gbm_create_device");
    printf("GBM backend: %s\n", gbm_device_get_backend_name(gbm));

    PFNEGLGETPLATFORMDISPLAYEXTPROC get_display =
        (PFNEGLGETPLATFORMDISPLAYEXTPROC)eglGetProcAddress("eglGetPlatformDisplayEXT");
    EGLDisplay dpy = get_display ? get_display(EGL_PLATFORM_GBM_KHR, gbm, NULL) : eglGetDisplay((EGLNativeDisplayType)gbm);
    EGLint major, minor;
    if (dpy == EGL_NO_DISPLAY || !eglInitialize(dpy, &major, &minor))
        return fail("eglInitialize");
    printf("EGL %d.%d, vendor %s\n", major, minor, eglQueryString(dpy, EGL_VENDOR));
    if (!eglBindAPI(EGL_OPENGL_ES_API))
        return fail("eglBindAPI");

    static const EGLint cfg_attrs[] = {EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT, EGL_SURFACE_TYPE, 0, EGL_NONE};
    EGLConfig cfg = NULL;
    EGLint n = 0;
    eglChooseConfig(dpy, cfg_attrs, &cfg, 1, &n);
    static const EGLint ctx_attrs[] = {EGL_CONTEXT_CLIENT_VERSION, 2, EGL_NONE};
    EGLContext ctx = eglCreateContext(dpy, n ? cfg : EGL_NO_CONFIG_KHR, EGL_NO_CONTEXT, ctx_attrs);
    if (ctx == EGL_NO_CONTEXT)
        return fail("eglCreateContext");
    if (!eglMakeCurrent(dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, ctx))
        return fail("eglMakeCurrent");
    printf("GL_RENDERER: %s\nGL_VERSION: %s\n", glGetString(GL_RENDERER), glGetString(GL_VERSION));
    printf("setup took %.3f s\n", now() - t0);

    GLuint rb, fbo;
    glGenRenderbuffers(1, &rb);
    glBindRenderbuffer(GL_RENDERBUFFER, rb);
    glRenderbufferStorage(GL_RENDERBUFFER, GL_RGBA8_OES, W, H);
    glGenFramebuffers(1, &fbo);
    glBindFramebuffer(GL_FRAMEBUFFER, fbo);
    glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, rb);
    if (glCheckFramebufferStatus(GL_FRAMEBUFFER) != GL_FRAMEBUFFER_COMPLETE)
        return fail("framebuffer incomplete");

    GLuint vs = shader(GL_VERTEX_SHADER,
                       "attribute vec2 pos;\n"
                       "void main() { gl_Position = vec4(pos, 0.0, 1.0); }\n");
    GLuint fs = shader(GL_FRAGMENT_SHADER,
                       "precision mediump float;\n"
                       "uniform vec4 color;\n"
                       "void main() { gl_FragColor = color; }\n");
    if (!vs || !fs)
        return fail("shader compile");
    GLuint prog = glCreateProgram();
    glAttachShader(prog, vs);
    glAttachShader(prog, fs);
    glBindAttribLocation(prog, 0, "pos");
    glLinkProgram(prog);
    GLint linked = 0;
    glGetProgramiv(prog, GL_LINK_STATUS, &linked);
    if (!linked)
        return fail("program link");
    glUseProgram(prog);
    glUniform4f(glGetUniformLocation(prog, "color"), 1.0f, 0.0f, 0.0f, 1.0f);

    static const GLfloat tri[] = {-0.8f, -0.8f, 0.8f, -0.8f, 0.0f, 0.8f};
    glVertexAttribPointer(0, 2, GL_FLOAT, GL_FALSE, 0, tri);
    glEnableVertexAttribArray(0);

    unsigned char px[W * H * 4];
    int frames = argc > 2 ? atoi(argv[2]) : 1;
    double t1 = now();
    for (int f = 0; f < frames; f++) {
        glViewport(0, 0, W, H);
        glClearColor(0.0f, 0.0f, 1.0f, 1.0f);
        glClear(GL_COLOR_BUFFER_BIT);
        glDrawArrays(GL_TRIANGLES, 0, 3);
        memset(px, 0, sizeof(px));
        glReadPixels(0, 0, W, H, GL_RGBA, GL_UNSIGNED_BYTE, px);
    }
    double dt = now() - t1;
    printf("%d frame(s) drawn and read back in %.3f s (%.1f ms each)\n", frames, dt, 1000 * dt / frames);
    if (glGetError() != GL_NO_ERROR)
        return fail("drawing");

    /* ASCII picture: '#' red, '.' blue, '?' anything else. */
    int red = 0, blue = 0, other = 0;
    for (int y = H - 1; y >= 0; y -= 4) {
        for (int x = 0; x < W; x += 2) {
            unsigned char *p = &px[(y * W + x) * 4];
            putchar(p[0] > 200 && p[2] < 50 ? '#' : p[2] > 200 && p[0] < 50 ? '.' : '?');
        }
        putchar('\n');
    }
    for (int i = 0; i < W * H; i++) {
        unsigned char *p = &px[i * 4];
        if (p[0] > 200 && p[1] < 50 && p[2] < 50)
            red++;
        else if (p[2] > 200 && p[0] < 50 && p[1] < 50)
            blue++;
        else
            other++;
    }
    unsigned char *c = &px[(H / 2 * W + W / 2) * 4], *k = &px[0];
    printf("center %02x%02x%02x%02x, corner %02x%02x%02x%02x; %d red, %d blue, %d other pixels\n",
           c[0], c[1], c[2], c[3], k[0], k[1], k[2], k[3], red, blue, other);
    /* The triangle covers 0.8*1.6/2 / 4 = 32% of the target. */
    int ok = c[0] > 200 && c[2] < 50 && k[2] > 200 && k[0] < 50 && red > W * H / 5 && red < W * H / 2;
    printf("%s: triangle on the Mali GPU\n", ok ? "PASS" : "FAIL");

    eglMakeCurrent(dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
    eglDestroyContext(dpy, ctx);
    eglTerminate(dpy);
    gbm_device_destroy(gbm);
    close(fd);
    return ok ? 0 : 1;
}
