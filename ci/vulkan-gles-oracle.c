// SPDX-License-Identifier: BSD-3-Clause
// Independent actual GLES source oracle for the initial Vulkan draw contract.
// Uses canonical existing shader sources; no substitute raster approximation.
#include <EGL/egl.h>
#include <GLES2/gl2.h>
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

enum { WIDTH = 32, HEIGHT = 24 };
static const char *directory;
static void die(const char *message) {
    fprintf(stderr, "%s (EGL 0x%x, GL 0x%x)\n", message, eglGetError(), glGetError());
    exit(1);
}
static char *read_source(const char *name) {
    char path[4096];
    int length = snprintf(path, sizeof(path), "%s/%s", directory, name);
    if (length < 0 || (size_t)length >= sizeof(path)) die("shader path");
    FILE *file = fopen(path, "rb");
    if (!file || fseek(file, 0, SEEK_END)) die("shader open");
    long size = ftell(file);
    if (size < 0 || fseek(file, 0, SEEK_SET)) die("shader length");
    char *text = calloc((size_t)size + 1, 1);
    if (!text || fread(text, 1, (size_t)size, file) != (size_t)size) die("shader read");
    fclose(file);
    return text;
}
static GLuint shader(GLenum stage, GLsizei count, const char **source) {
    GLuint result = glCreateShader(stage);
    glShaderSource(result, count, source, NULL);
    glCompileShader(result);
    GLint compiled;
    glGetShaderiv(result, GL_COMPILE_STATUS, &compiled);
    if (!compiled) {
        GLchar log[8192];
        glGetShaderInfoLog(result, sizeof(log), NULL, log);
        fprintf(stderr, "%s\n", log);
        die("shader compile");
    }
    return result;
}
static GLuint program(const char *vertex_name, const char *fragment_name) {
    char *vertex = read_source(vertex_name);
    const char *vs[] = { vertex };
    char *precision = read_source("clipped_precision.glsl");
    char *clip = read_source("rounded_clip.glsl");
    char *body = read_source(fragment_name);
    char *main = read_source("clipped_main.glsl");
    GLint range[2], bits;
    glGetShaderPrecisionFormat(GL_FRAGMENT_SHADER, GL_HIGH_FLOAT, range, &bits);
    const char *fs[] = {
        bits > 0 ? "#define CUTEFISH_FRAGMENT_HIGHP 1\n" : "",
        precision, clip, body, main
    };
    GLuint vert = shader(GL_VERTEX_SHADER, 1, vs);
    GLuint frag = shader(GL_FRAGMENT_SHADER, 5, fs);
    GLuint result = glCreateProgram();
    glAttachShader(result, vert);
    glAttachShader(result, frag);
    glBindAttribLocation(result, 0, "aPosition");
    glBindAttribLocation(result, 1, "aTexCoord");
    glLinkProgram(result);
    GLint linked;
    glGetProgramiv(result, GL_LINK_STATUS, &linked);
    if (!linked) {
        GLchar log[8192];
        glGetProgramInfoLog(result, sizeof(log), NULL, log);
        fprintf(stderr, "%s\n", log);
        die("program link");
    }
    glDeleteShader(vert);
    glDeleteShader(frag);
    free(vertex); free(precision); free(clip); free(body); free(main);
    return result;
}
#define UNIFORM(name) glGetUniformLocation(p, name)
static void clips(GLuint p, int count) {
    GLfloat bounds[16 * 4] = {2,14,12,8,6,16,-4,4};
    GLfloat radii[16 * 2] = {4,4,2,2};
    glUniform1i(UNIFORM("uClipCount"), count);
    glUniform1i(UNIFORM("uOutputTransform"), 0);
    glUniform4f(UNIFORM("uViewportRect"), 0, 0, WIDTH, HEIGHT);
    glUniform1f(UNIFORM("uContinuousCorners"), 1);
    glUniform4fv(UNIFORM("uClips[0]"), 16, bounds);
    glUniform2fv(UNIFORM("uClipRadii[0]"), 16, radii);
    glUniform4f(UNIFORM("uOutlineBounds"), 0, 0, 0, 0);
    glUniform2f(UNIFORM("uOutlineRadius"), 0, 0);
    glUniform1f(UNIFORM("uOutlineWidth"), 0);
}
static void quad(float x, float y, float w, float h, int texture) {
    float x0 = 2*x/WIDTH-1, y0 = 1-2*y/HEIGHT;
    float x1 = 2*(x+w)/WIDTH-1, y1 = 1-2*(y+h)/HEIGHT;
    GLfloat pos[] = {x0,y0,x1,y0,x0,y1,x1,y1};
    GLfloat uv[] = {0,0,1,0,0,1,1,1};
    GLushort indices[] = {0,1,2,2,1,3};
    glEnableVertexAttribArray(0);
    glVertexAttribPointer(0, 2, GL_FLOAT, GL_FALSE, 0, pos);
    if (texture) {
        glEnableVertexAttribArray(1);
        glVertexAttribPointer(1, 2, GL_FLOAT, GL_FALSE, 0, uv);
    }
    glDrawElements(GL_TRIANGLES, 6, GL_UNSIGNED_SHORT, indices);
    glDisableVertexAttribArray(0);
    if (texture) glDisableVertexAttribArray(1);
    if (glGetError() != GL_NO_ERROR) die("draw");
}
static void fill(GLuint p, float x, float y, float w, float h,
                 float r, float g, float b, float a, int clip_count) {
    glUseProgram(p);
    clips(p, clip_count);
    glUniform4f(UNIFORM("uColor"), r*a, g*a, b*a, a);
    if (a < 1 || clip_count) {
        glEnable(GL_BLEND);
        glBlendFunc(GL_ONE, GL_ONE_MINUS_SRC_ALPHA);
    } else {
        glDisable(GL_BLEND);
    }
    quad(x,y,w,h,0);
    glDisable(GL_BLEND);
}
int main(int argc, char **argv) {
    if (argc != 3) {
        fprintf(stderr, "usage: %s canonical-shader-directory output.rgba\n", argv[0]);
        return 2;
    }
    directory = argv[1];
    EGLDisplay display = eglGetDisplay(EGL_DEFAULT_DISPLAY);
    EGLint major,minor;
    if (display == EGL_NO_DISPLAY || !eglInitialize(display, &major, &minor))
        die("EGL surfaceless initialize");
    const EGLint attributes[] = {
        EGL_SURFACE_TYPE,EGL_PBUFFER_BIT,EGL_RENDERABLE_TYPE,EGL_OPENGL_ES2_BIT,
        EGL_RED_SIZE,8,EGL_GREEN_SIZE,8,EGL_BLUE_SIZE,8,EGL_ALPHA_SIZE,8,EGL_NONE
    };
    EGLConfig config;
    EGLint count;
    if (!eglChooseConfig(display,attributes,&config,1,&count) || count != 1)
        die("EGL RGBA8 config");
    EGLint red,green,blue,alpha;
    if (!eglGetConfigAttrib(display,config,EGL_RED_SIZE,&red) ||
        !eglGetConfigAttrib(display,config,EGL_GREEN_SIZE,&green) ||
        !eglGetConfigAttrib(display,config,EGL_BLUE_SIZE,&blue) ||
        !eglGetConfigAttrib(display,config,EGL_ALPHA_SIZE,&alpha) ||
        red != 8 || green != 8 || blue != 8 || alpha != 8) die("EGL non-RGBA8 config");
    const EGLint surface_attributes[] = {EGL_WIDTH,WIDTH,EGL_HEIGHT,HEIGHT,EGL_NONE};
    const EGLint context_attributes[] = {EGL_CONTEXT_CLIENT_VERSION,2,EGL_NONE};
    EGLSurface surface=eglCreatePbufferSurface(display,config,surface_attributes);
    if (!eglBindAPI(EGL_OPENGL_ES_API)) die("EGL bind API");
    EGLContext context=eglCreateContext(display,config,EGL_NO_CONTEXT,context_attributes);
    if (surface == EGL_NO_SURFACE || context == EGL_NO_CONTEXT ||
        !eglMakeCurrent(display,surface,surface,context)) die("EGL current");
    printf("EGL %d.%d GL %s renderer %s\n",major,minor,glGetString(GL_VERSION),glGetString(GL_RENDERER));
    GLuint color=program("color_vertex_shader.glsl","color_fragment_shader.glsl");
    GLuint p=program("texture_vertex_shader.glsl","texture_fragment_shader.glsl");
    glViewport(0,0,WIDTH,HEIGHT);
    glDisable(GL_DITHER);
    glDisable(GL_BLEND);
    glClearColor(16.f/255,32.f/255,64.f/255,1);
    glClear(GL_COLOR_BUFFER_BIT);
    fill(color,2,2,12,10,1,0,0,1,0);
    fill(color,6,5,10,8,0,0,1,0.5f,0);
    // These premultiplied texels are numeric row zero followed by row one.
    // The target UV (0,0) is top-left; no implicit storage-origin flip.
    const GLubyte texels[] = {255,0,0,255, 0,255,0,255,
                              0,0,255,255, 128,128,0,128};
    GLuint texture;
    glGenTextures(1,&texture);
    glActiveTexture(GL_TEXTURE0);
    glBindTexture(GL_TEXTURE_2D,texture);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MIN_FILTER,GL_LINEAR);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MAG_FILTER,GL_LINEAR);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_S,GL_CLAMP_TO_EDGE);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_T,GL_CLAMP_TO_EDGE);
    glTexImage2D(GL_TEXTURE_2D,0,GL_RGBA,2,2,0,GL_RGBA,GL_UNSIGNED_BYTE,texels);
    glUseProgram(p);
    clips(p,0);
    glUniform1i(UNIFORM("uTexture"),0);
    glUniform1f(UNIFORM("uAlpha"),1);
    glUniform1f(UNIFORM("uSwizzle"),0);
    glUniform1f(UNIFORM("uHasAlpha"),1);
    glEnable(GL_BLEND);
    glBlendFunc(GL_ONE,GL_ONE_MINUS_SRC_ALPHA);
    quad(18,2,8,8,1);
    glDisable(GL_BLEND);
    fill(color,2,14,12,8,0,1,0,1,2);
    GLubyte data[WIDTH*HEIGHT*4];
    glReadPixels(0,0,WIDTH,HEIGHT,GL_RGBA,GL_UNSIGNED_BYTE,data);
    if (glGetError() != GL_NO_ERROR) die("readback");
    FILE *output = fopen(argv[2], "wb");
    if (!output) die("output file");
    for (int y=HEIGHT-1; y>=0; y--) {
        if (fwrite(data+y*WIDTH*4,1,WIDTH*4,output) != WIDTH*4)
            die("output write");
    }
    if (fclose(output)) die("output close");
    glDeleteTextures(1,&texture);
    glDeleteProgram(color);
    glDeleteProgram(p);
    eglMakeCurrent(display,EGL_NO_SURFACE,EGL_NO_SURFACE,EGL_NO_CONTEXT);
    eglDestroyContext(display,context);
    eglDestroySurface(display,surface);
    eglTerminate(display);
    return 0;
}
