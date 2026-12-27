/*
 * glwin: OpenGL ES 2 in an Orbital window through Mesa's Redox EGL platform
 * (Panfrost on rk3399-gpud when available, swrast otherwise).
 *
 *   glwin [frames] [width] [height]
 *
 * Draws a spinning triangle, then checks that the GPU's pixels arrived in
 * the Orbital window's buffer. Prints the renderer and the frame rate.
 */
#include <EGL/egl.h>
#include <GLES2/gl2.h>
#include <math.h>
#include <orbital.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <time.h>

static double now(void)
{
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return ts.tv_sec + ts.tv_nsec / 1e9;
}

static GLuint shader(GLenum type, const char *src)
{
    GLuint s = glCreateShader(type);
    glShaderSource(s, 1, &src, NULL);
    glCompileShader(s);
    GLint ok = 0;
    glGetShaderiv(s, GL_COMPILE_STATUS, &ok);
    return ok ? s : 0;
}

int main(int argc, char **argv)
{
    int frames = argc > 1 ? atoi(argv[1]) : 120;
    int w = argc > 2 ? atoi(argv[2]) : 320;
    int h = argc > 3 ? atoi(argv[3]) : 240;

    void *win = orb_window_new(100, 100, w, h, "glwin (Mali-T860)");
    if (!win) {
        printf("FAIL: orb_window_new\n");
        return 1;
    }

    double t0 = now();
    EGLDisplay dpy = eglGetDisplay(EGL_DEFAULT_DISPLAY);
    EGLint major, minor;
    if (!eglInitialize(dpy, &major, &minor)) {
        printf("FAIL: eglInitialize 0x%x\n", eglGetError());
        return 1;
    }
    eglBindAPI(EGL_OPENGL_ES_API);
    static const EGLint cfg_attrs[] = {EGL_SURFACE_TYPE, EGL_WINDOW_BIT, EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT,
                                       EGL_RED_SIZE, 8, EGL_GREEN_SIZE, 8, EGL_BLUE_SIZE, 8, EGL_ALPHA_SIZE, 8,
                                       EGL_NONE};
    EGLConfig cfg;
    EGLint n = 0;
    if (!eglChooseConfig(dpy, cfg_attrs, &cfg, 1, &n) || n < 1) {
        printf("FAIL: no window config\n");
        return 1;
    }
    EGLSurface surf = eglCreateWindowSurface(dpy, cfg, (EGLNativeWindowType)(intptr_t)orb_window_fd(win), NULL);
    static const EGLint ctx_attrs[] = {EGL_CONTEXT_CLIENT_VERSION, 2, EGL_NONE};
    EGLContext ctx = eglCreateContext(dpy, cfg, EGL_NO_CONTEXT, ctx_attrs);
    if (surf == EGL_NO_SURFACE || ctx == EGL_NO_CONTEXT || !eglMakeCurrent(dpy, surf, surf, ctx)) {
        printf("FAIL: surface/context 0x%x\n", eglGetError());
        return 1;
    }
    printf("GL_RENDERER: %s\nsetup %.3f s, window %dx%d\n", glGetString(GL_RENDERER), now() - t0, w, h);

    GLuint prog = glCreateProgram();
    glAttachShader(prog, shader(GL_VERTEX_SHADER,
                                "attribute vec2 pos;\n"
                                "uniform float angle;\n"
                                "varying vec3 c;\n"
                                "void main() {\n"
                                "  float s = sin(angle), k = cos(angle);\n"
                                "  gl_Position = vec4(k * pos.x - s * pos.y, s * pos.x + k * pos.y, 0.0, 1.0);\n"
                                "  c = vec3(pos.x + 0.5, pos.y + 0.5, 0.5);\n"
                                "}\n"));
    glAttachShader(prog, shader(GL_FRAGMENT_SHADER,
                                "precision mediump float;\n"
                                "varying vec3 c;\n"
                                "void main() { gl_FragColor = vec4(c, 1.0); }\n"));
    glBindAttribLocation(prog, 0, "pos");
    glLinkProgram(prog);
    glUseProgram(prog);
    GLint angle = glGetUniformLocation(prog, "angle");
    static const GLfloat tri[] = {-0.7f, -0.6f, 0.7f, -0.6f, 0.0f, 0.8f};
    glVertexAttribPointer(0, 2, GL_FLOAT, GL_FALSE, 0, tri);
    glEnableVertexAttribArray(0);

    /* With GLWIN_PHASES set, glFinish separates GPU time from the swap. */
    int phases = getenv("GLWIN_PHASES") != NULL;
    double t_draw = 0, t_finish = 0, t_swap = 0;
    double t1 = now();
    for (int f = 0; f < frames; f++) {
        double a = now();
        glViewport(0, 0, w, h);
        glClearColor(0.1f, 0.1f, 0.2f, 1.0f);
        glClear(GL_COLOR_BUFFER_BIT);
        /* The last frame is unrotated, for the pixel check below. */
        glUniform1f(angle, f == frames - 1 ? 0.0f : f * 0.05f);
        glDrawArrays(GL_TRIANGLES, 0, 3);
        double b = now();
        if (phases)
            glFinish();
        double c = now();
        eglSwapBuffers(dpy, surf);
        double d = now();
        t_draw += b - a;
        t_finish += c - b;
        t_swap += d - c;
    }
    double dt = now() - t1;
    printf("%d frames in %.2f s: %.1f fps\n", frames, dt, frames / dt);
    printf("per frame: draw calls %.2f ms, glFinish %.2f ms, eglSwapBuffers %.2f ms\n",
           1000 * t_draw / frames, 1000 * t_finish / frames, 1000 * t_swap / frames);

    /* The window buffer is 0xAARRGGBB. Corner: the clear color (0x1a1a33);
     * center: inside the triangle (green and red well above the clear). */
    uint32_t *data = orb_window_data(win);
    uint32_t corner = data[2 * w + 2], center = data[(h / 2) * w + w / 2];
    int ok = (corner & 0xffffff) == 0x1a1a33 && ((center >> 8) & 0xff) > 0x60 && ((center >> 16) & 0xff) > 0x60;
    printf("window corner %08x, center %08x\n%s: GL frames reached the Orbital window\n", corner, center,
           ok ? "PASS" : "FAIL");

    eglMakeCurrent(dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
    eglDestroyContext(dpy, ctx);
    eglDestroySurface(dpy, surf);
    eglTerminate(dpy);
    return ok ? 0 : 1;
}
