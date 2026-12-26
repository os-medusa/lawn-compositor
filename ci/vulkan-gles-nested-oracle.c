// SPDX-License-Identifier: BSD-3-Clause
// Exact source GLES offscreen fractional allocation/orientation fixture.
// Source: gl_render_pass.rs::render_to_texture, egl_renderer_draw.rs::texture_quad.
#define main lawn_gles_primitive_oracle
#include "vulkan-gles-oracle.c"
#undef main

typedef struct {GLuint texture,fbo;int w,h;} Target;
static Target target(int w,int h) {
    Target t={.w=w,.h=h};
    glGenTextures(1,&t.texture);glBindTexture(GL_TEXTURE_2D,t.texture);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MIN_FILTER,GL_LINEAR);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MAG_FILTER,GL_LINEAR);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_S,GL_CLAMP_TO_EDGE);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_T,GL_CLAMP_TO_EDGE);
    glTexImage2D(GL_TEXTURE_2D,0,GL_RGBA,w,h,0,GL_RGBA,GL_UNSIGNED_BYTE,NULL);
    glGenFramebuffers(1,&t.fbo);glBindFramebuffer(GL_FRAMEBUFFER,t.fbo);
    glFramebufferTexture2D(GL_FRAMEBUFFER,GL_COLOR_ATTACHMENT0,GL_TEXTURE_2D,t.texture,0);
    if(glCheckFramebufferStatus(GL_FRAMEBUFFER)!=GL_FRAMEBUFFER_COMPLETE)die("nested FBO");
    return t;
}
static void bind_target(Target t){glBindFramebuffer(GL_FRAMEBUFFER,t.fbo);glViewport(0,0,t.w,t.h);}
static void save(Target t,const char *dir,const char *name){
    bind_target(t);size_t row=(size_t)t.w*4;
    unsigned char *pixels=malloc(row*(size_t)t.h);if(!pixels)die("nested read");
    glReadPixels(0,0,t.w,t.h,GL_RGBA,GL_UNSIGNED_BYTE,pixels);
    if(glGetError()!=GL_NO_ERROR)die("nested readback");
    char path[4096];int n=snprintf(path,sizeof(path),"%s/%s",dir,name);
    if(n<0||(size_t)n>=sizeof(path))die("nested output path");
    FILE *f=fopen(path,"wb");if(!f)die("nested output");
    for(int y=t.h-1;y>=0;y--)if(fwrite(pixels+(size_t)y*row,1,row,f)!=row)die("nested write");
    if(fclose(f))die("nested close");
    free(pixels);
}
static void draw(Target output,float x,float y,float w,float h,const GLfloat *uv){
    // The canonical quad calculation uses f64 geometry then casts each
    // resulting clip-space coordinate to f32 exactly once.
    float x0=(float)(2.0*(double)x/output.w-1.0),y0=(float)(1.0-2.0*(double)y/output.h);
    float x1=(float)(2.0*((double)x+w)/output.w-1.0),y1=(float)(1.0-2.0*((double)y+h)/output.h);
    GLfloat xy[]={x0,y0,x1,y0,x0,y1,x1,y1};
    glEnableVertexAttribArray(0);
    glVertexAttribPointer(0,2,GL_FLOAT,GL_FALSE,0,xy);
    if(uv){
        glEnableVertexAttribArray(1);
        glVertexAttribPointer(1,2,GL_FLOAT,GL_FALSE,0,uv);
    }
    glDrawArrays(GL_TRIANGLE_STRIP,0,4);
    glDisableVertexAttribArray(0);if(uv)glDisableVertexAttribArray(1);
    if(glGetError()!=GL_NO_ERROR)die("nested draw");
}
static void solid(GLuint p,Target output,float x,float y,float w,float h,float r,float g,float b){
    glUseProgram(p);clips(p,0);glDisable(GL_BLEND);
    glUniform4f(UNIFORM("uColor"),r,g,b,1);
    draw(output,x,y,w,h,NULL);
}
static void dispose(Target t){glDeleteFramebuffers(1,&t.fbo);glDeleteTextures(1,&t.texture);}
#ifdef LAWN_GLES_NESTED_EMBEDDED
int lawn_gles_nested_oracle(int argc,char **argv)
#else
int main(int argc,char **argv)
#endif
{
    if(argc!=3){fprintf(stderr,"usage: %s shader-directory output-dir\n",argv[0]);return 2;}
    directory=argv[1];
    EGLDisplay display=eglGetDisplay(EGL_DEFAULT_DISPLAY);EGLint major,minor;
    if(display==EGL_NO_DISPLAY||!eglInitialize(display,&major,&minor))die("EGL initialize");
    const EGLint ca[]={EGL_SURFACE_TYPE,EGL_PBUFFER_BIT,EGL_RENDERABLE_TYPE,EGL_OPENGL_ES2_BIT,
      EGL_RED_SIZE,8,EGL_GREEN_SIZE,8,EGL_BLUE_SIZE,8,EGL_ALPHA_SIZE,8,EGL_NONE};
    EGLConfig config;EGLint count;
    if(!eglChooseConfig(display,ca,&config,1,&count)||count!=1)die("EGL config");
    const EGLint sa[]={EGL_WIDTH,9,EGL_HEIGHT,9,EGL_NONE},ctx[]={EGL_CONTEXT_CLIENT_VERSION,2,EGL_NONE};
    EGLSurface surface=eglCreatePbufferSurface(display,config,sa);
    if(!eglBindAPI(EGL_OPENGL_ES_API))die("bind API");
    EGLContext context=eglCreateContext(display,config,EGL_NO_CONTEXT,ctx);
    if(surface==EGL_NO_SURFACE||context==EGL_NO_CONTEXT||!eglMakeCurrent(display,surface,surface,context))die("current");
    printf("EGL %d.%d GL %s renderer %s\n",major,minor,glGetString(GL_VERSION),glGetString(GL_RENDERER));
    glDisable(GL_DITHER);
    GLuint color=program("color_vertex_shader.glsl","color_fragment_shader.glsl");
    GLuint p=program("texture_vertex_shader.glsl","texture_fragment_shader.glsl");
    Target parent=target(9,9),nested=target(6,6),independent=target(3,2);
    // Parent logical viewport (7,11,6,6), scale 1.5 => 9x9 device.
    // Bounds (8,12,3,3): device rect (1.5,1.5,4.5,4.5);
    // enclosing origin (1,1), allocation ceil(4.5)+1=6 in both axes.
    // The actual texture content rect relative to allocation is
    // (.5,.5,4.5,4.5), not the whole 6x6.
    bind_target(parent);glClearColor(1,0,0,1);glClear(GL_COLOR_BUFFER_BIT);
    bind_target(nested);glClearColor(0,0,0,0);glClear(GL_COLOR_BUFFER_BIT);
    solid(color,nested,.5f,.5f,4.5f,4.5f,0,1,0);
    save(nested,argv[2],"fractional-nested-local.rgba");
    // Independent render_to_image target must not alter parent/nested contents.
    bind_target(independent);glClearColor(0,0,0,0);glClear(GL_COLOR_BUFFER_BIT);
    solid(color,independent,0,0,3,1,0,0,1);
    solid(color,independent,0,1,3,1,1,1,0);
    save(independent,argv[2],"fractional-nested-private-readback.rgba");
    bind_target(parent);glUseProgram(p);clips(p,0);
    glActiveTexture(GL_TEXTURE0);glBindTexture(GL_TEXTURE_2D,nested.texture);
    glUniform1i(UNIFORM("uTexture"),0);
    glUniform1f(UNIFORM("uAlpha"),1);glUniform1f(UNIFORM("uSwizzle"),0);glUniform1f(UNIFORM("uHasAlpha"),1);
    // Existing texture_mapping + inverted=true of a GLES FBO texture.
    float left=(float)(.5/6.0),right=(float)((.5+4.5)/6.0);
    float top=(float)(1.0-.5/6.0),bottom=(float)(1.0-(.5+4.5)/6.0);
    GLfloat uv[]={left,top,right,top,left,bottom,right,bottom};
    glEnable(GL_BLEND);glBlendFunc(GL_ONE,GL_ONE_MINUS_SRC_ALPHA);
    draw(parent,1.5f,1.5f,4.5f,4.5f,uv);
    glDisable(GL_BLEND);save(parent,argv[2],"fractional-nested.rgba");
    glBindTexture(GL_TEXTURE_2D,0);
    glDeleteProgram(color);glDeleteProgram(p);dispose(independent);dispose(nested);dispose(parent);
    eglMakeCurrent(display,EGL_NO_SURFACE,EGL_NO_SURFACE,EGL_NO_CONTEXT);
    eglDestroyContext(display,context);eglDestroySurface(display,surface);eglTerminate(display);
    return 0;
}
