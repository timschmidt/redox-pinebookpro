/*
 * sdlgl: legacy desktop OpenGL (immediate mode) through SDL2's Orbital
 * backend, linked like Redox's SDL2 games (gl* from libOSMesa). With the
 * EGL path SDL renders on the GPU; otherwise OSMesa renders in software.
 *
 *   sdlgl [frames] [width] [height]
 */
#include <GL/gl.h>
#include <SDL2/SDL.h>
#include <stdio.h>
#include <stdlib.h>

int main(int argc, char **argv)
{
    int frames = argc > 1 ? atoi(argv[1]) : 300;
    int w = argc > 2 ? atoi(argv[2]) : 320;
    int h = argc > 3 ? atoi(argv[3]) : 240;

    if (SDL_Init(SDL_INIT_VIDEO) != 0) {
        printf("FAIL: SDL_Init: %s\n", SDL_GetError());
        return 1;
    }
    SDL_GL_SetAttribute(SDL_GL_DEPTH_SIZE, 16);
    SDL_Window *win = SDL_CreateWindow("sdlgl", 120, 120, w, h, SDL_WINDOW_OPENGL);
    SDL_GLContext ctx = win ? SDL_GL_CreateContext(win) : NULL;
    if (!ctx) {
        printf("FAIL: %s\n", SDL_GetError());
        return 1;
    }
    printf("GL_RENDERER: %s\nGL_VERSION: %s\n", glGetString(GL_RENDERER), glGetString(GL_VERSION));

    glEnable(GL_DEPTH_TEST);
    Uint64 t0 = SDL_GetPerformanceCounter();
    for (int f = 0; f < frames; f++) {
        SDL_Event ev;
        while (SDL_PollEvent(&ev))
            ;
        glViewport(0, 0, w, h);
        glClearColor(0.0f, 0.0f, 0.3f, 1.0f);
        glClear(GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT);
        glMatrixMode(GL_MODELVIEW);
        glLoadIdentity();
        glRotatef(f == frames - 1 ? 0.0f : f * 2.0f, 0, 0, 1);
        glBegin(GL_TRIANGLES);
        glColor3f(1, 0, 0);
        glVertex2f(-0.7f, -0.6f);
        glColor3f(0, 1, 0);
        glVertex2f(0.7f, -0.6f);
        glColor3f(1, 1, 0);
        glVertex2f(0.0f, 0.8f);
        glEnd();
        if (f == frames - 1) {
            unsigned char px[4] = {0}, bg[4] = {0};
            glReadPixels(w / 2, h / 2, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, px);
            glReadPixels(2, 2, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, bg);
            int ok = px[0] > 0x80 && px[1] > 0x40 && px[2] < 0x40 && bg[2] > 0x40 && bg[0] < 0x20;
            printf("center %02x%02x%02x, corner %02x%02x%02x\n%s: legacy GL frame\n", px[0], px[1], px[2], bg[0],
                   bg[1], bg[2], ok ? "PASS" : "FAIL");
        }
        SDL_GL_SwapWindow(win);
    }
    double dt = (double)(SDL_GetPerformanceCounter() - t0) / SDL_GetPerformanceFrequency();
    printf("%d frames in %.2f s: %.1f fps (%dx%d)\n", frames, dt, frames / dt, w, h);

    SDL_GL_DeleteContext(ctx);
    SDL_DestroyWindow(win);
    SDL_Quit();
    return 0;
}
