// SPDX-License-Identifier: BSD-3-Clause
// Actual GLES source geometry tie and encoded native RGB multiplication.
#define LAWN_GLES_NESTED_EMBEDDED
#include "vulkan-gles-nested-oracle.c"
#undef LAWN_GLES_NESTED_EMBEDDED
static void gradient(GLuint p,Target root) {
    const GLubyte pixels[]={255,0,0,255,0,255,0,255,0,0,255,255,255,255,0,255};
    GLuint t;glGenTextures(1,&t);glBindTexture(GL_TEXTURE_2D,t);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MIN_FILTER,GL_LINEAR);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MAG_FILTER,GL_LINEAR);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_S,GL_CLAMP_TO_EDGE);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_T,GL_CLAMP_TO_EDGE);
    glTexImage2D(GL_TEXTURE_2D,0,GL_RGBA,2,2,0,GL_RGBA,GL_UNSIGNED_BYTE,pixels);
    glUseProgram(p);clips(p,0);glUniform1i(UNIFORM("uTexture"),0);
    glUniform1f(UNIFORM("uAlpha"),1);glUniform1f(UNIFORM("uSwizzle"),0);
    glUniform1f(UNIFORM("uHasAlpha"),1);glDisable(GL_BLEND);
    GLfloat uv[]={0,0,1,0,0,1,1,1};
    draw(root,5,1.5f,4,4,uv);glBindTexture(GL_TEXTURE_2D,0);glDeleteTextures(1,&t);
}
static void raster(const char *out) {
    Target root=target(9,9);bind_target(root);
    glClearColor(0,0,0,1);glClear(GL_COLOR_BUFFER_BIT);
    GLuint color=program("color_vertex_shader.glsl","color_fragment_shader.glsl");
    GLuint texture=program("texture_vertex_shader.glsl","texture_fragment_shader.glsl");
    solid(color,root,0,1.5f,4,4,1,0,0);
    gradient(texture,root);
    solid(color,root,.2f,6.25f,4,2,0,1,1);
    save(root,out,"raster-tie.rgba");
    glDeleteProgram(color);glDeleteProgram(texture);dispose(root);
}
static void tint(const char *out,int clipped) {
    Target root=target(9,9);bind_target(root);
    GLuint p=program("color_vertex_shader.glsl","color_fragment_shader.glsl");
    // Source raw SDR clear: nonopaque straight values (exact legacy behavior).
    glClearColor(64.f/255,128.f/255,192.f/255,.5f);glClear(GL_COLOR_BUFFER_BIT);
    solid(p,root,1,1,3,3,.8f,.4f,.2f);
    save(root,out,"tint-before.rgba");
    // Actual original tint_sdr_frame: full native viewport, no scissor, source
    // current rounded clips, ZERO/SRC_COLOR RGB and ZERO/ONE alpha.
    glUseProgram(p);clips(p,0);glUniform4f(UNIFORM("uViewportRect"),0,0,9,9);
    if(clipped){
        GLfloat rect[]={1,1,7,7},r[]={2,2};
        glUniform1i(UNIFORM("uClipCount"),1);
        glUniform4fv(UNIFORM("uClips[0]"),1,rect);glUniform2fv(UNIFORM("uClipRadii[0]"),1,r);
    }
    glUniform4f(UNIFORM("uColor"),.5f,.75f,.25f,1);
    glEnable(GL_BLEND);glBlendFuncSeparate(GL_ZERO,GL_SRC_COLOR,GL_ZERO,GL_ONE);
    draw(root,0,0,9,9,NULL);
    glDisable(GL_BLEND);save(root,out,clipped?"tint-clipped.rgba":"tint-final.rgba");
    glDeleteProgram(p);dispose(root);
}
int main(int argc,char **argv) {
    if(argc!=3){fprintf(stderr,"usage: %s shader-directory output-directory\n",argv[0]);return 2;}
    directory=argv[1];EGLDisplay display=eglGetDisplay(EGL_DEFAULT_DISPLAY);EGLint major,minor;
    if(display==EGL_NO_DISPLAY||!eglInitialize(display,&major,&minor))die("EGL initialize");
    const EGLint ca[]={EGL_SURFACE_TYPE,EGL_PBUFFER_BIT,EGL_RENDERABLE_TYPE,EGL_OPENGL_ES2_BIT,
      EGL_RED_SIZE,8,EGL_GREEN_SIZE,8,EGL_BLUE_SIZE,8,EGL_ALPHA_SIZE,8,EGL_NONE};
    EGLConfig config;EGLint count;if(!eglChooseConfig(display,ca,&config,1,&count)||count!=1)die("EGL config");
    const EGLint sa[]={EGL_WIDTH,9,EGL_HEIGHT,9,EGL_NONE},ctx[]={EGL_CONTEXT_CLIENT_VERSION,2,EGL_NONE};
    EGLSurface surface=eglCreatePbufferSurface(display,config,sa);
    if(!eglBindAPI(EGL_OPENGL_ES_API))die("bind API");
    EGLContext context=eglCreateContext(display,config,EGL_NO_CONTEXT,ctx);
    if(surface==EGL_NO_SURFACE||context==EGL_NO_CONTEXT||!eglMakeCurrent(display,surface,surface,context))die("current");
    printf("EGL %d.%d GL %s renderer %s\n",major,minor,glGetString(GL_VERSION),glGetString(GL_RENDERER));
    glDisable(GL_DITHER);raster(argv[2]);tint(argv[2],0);tint(argv[2],1);
    eglMakeCurrent(display,EGL_NO_SURFACE,EGL_NO_SURFACE,EGL_NO_CONTEXT);
    eglDestroyContext(display,context);eglDestroySurface(display,surface);eglTerminate(display);
    return 0;
}
