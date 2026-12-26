// SPDX-License-Identifier: BSD-3-Clause
// Independent actual source GL mipmap generation and draw-time LOD limit.
#include <GLES3/gl3.h>
#define main primitive_oracle_main
#include "vulkan-gles-oracle.c"
#undef main
static void write_image(const char *out,const char *name,int w,int h,
                        const unsigned char *pixels,int reverse) {
    char path[4096];int n=snprintf(path,sizeof(path),"%s/%s",out,name);
    if(n<0||(size_t)n>=sizeof(path))die("mipmap output path");
    FILE *f=fopen(path,"wb");if(!f)die("mipmap output");
    for(int y=0;y<h;y++){
        int row=reverse?h-1-y:y;
        if(fwrite(pixels+(size_t)row*w*4,1,(size_t)w*4,f)!=(size_t)w*4)die("mipmap write");
    }
    if(fclose(f))die("mipmap close");
}
static void save_mips(const char *out,GLuint texture){
    GLuint fbo;glGenFramebuffers(1,&fbo);glBindFramebuffer(GL_FRAMEBUFFER,fbo);
    for(int level=0,w=17,h=13;;level++,w=w>1?w/2:1,h=h>1?h/2:1){
        glFramebufferTexture2D(GL_FRAMEBUFFER,GL_COLOR_ATTACHMENT0,GL_TEXTURE_2D,texture,level);
        if(glCheckFramebufferStatus(GL_FRAMEBUFFER)!=GL_FRAMEBUFFER_COMPLETE)die("mip framebuffer");
        unsigned char *data=malloc((size_t)w*h*4);if(!data)die("mip read allocation");
        glReadPixels(0,0,w,h,GL_RGBA,GL_UNSIGNED_BYTE,data);if(glGetError()!=GL_NO_ERROR)die("mip read");
        char name[128];snprintf(name,sizeof(name),"mipmap-level-%d.rgba",level);
        // Uploaded texture's v0 is logical top; preserve texture row order.
        write_image(out,name,w,h,data,0);free(data);
        if(w==1&&h==1)break;
    }
    glBindFramebuffer(GL_FRAMEBUFFER,0);glDeleteFramebuffers(1,&fbo);
}
static void scene(GLuint p,GLuint texture,const char *out,const char *name,float max_lod,int linear){
    glBindFramebuffer(GL_FRAMEBUFFER,0);glViewport(0,0,32,24);
    glClearColor(16.f/255,32.f/255,64.f/255,1);glClear(GL_COLOR_BUFFER_BIT);
    glUseProgram(p);clips(p,0);glActiveTexture(GL_TEXTURE0);glBindTexture(GL_TEXTURE_2D,texture);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MIN_FILTER,linear?GL_LINEAR:GL_LINEAR_MIPMAP_LINEAR);
    glTexParameterf(GL_TEXTURE_2D,GL_TEXTURE_MAX_LOD,max_lod);
    glUniform1i(UNIFORM("uTexture"),0);glUniform1f(UNIFORM("uAlpha"),.8f);
    glUniform1f(UNIFORM("uSwizzle"),0);glUniform1f(UNIFORM("uHasAlpha"),1);
    glEnable(GL_BLEND);glBlendFunc(GL_ONE,GL_ONE_MINUS_SRC_ALPHA);
    // Nontrivial two-axis minification, second draw magnifies one dimension.
    quad(2,2,5,4,1);quad(9,2,17,13,1);
    glDisable(GL_BLEND);unsigned char data[32*24*4];
    glReadPixels(0,0,32,24,GL_RGBA,GL_UNSIGNED_BYTE,data);
    if(glGetError()!=GL_NO_ERROR)die("mip scene readback");
    write_image(out,name,32,24,data,1);
}
#ifdef LAWN_GLES_MIPMAP_EMBEDDED
int lawn_gles_mipmap_oracle(int argc,char **argv)
#else
int main(int argc,char **argv)
#endif
{
    if(argc!=3){fprintf(stderr,"usage: %s shader-dir output-dir\n",argv[0]);return 2;}
    directory=argv[1];EGLDisplay display=eglGetDisplay(EGL_DEFAULT_DISPLAY);EGLint major,minor;
    if(display==EGL_NO_DISPLAY||!eglInitialize(display,&major,&minor))die("EGL initialize");
    const EGLint ca[]={EGL_SURFACE_TYPE,EGL_PBUFFER_BIT,EGL_RENDERABLE_TYPE,EGL_OPENGL_ES3_BIT,
      EGL_RED_SIZE,8,EGL_GREEN_SIZE,8,EGL_BLUE_SIZE,8,EGL_ALPHA_SIZE,8,EGL_NONE};
    EGLConfig config;EGLint count;if(!eglChooseConfig(display,ca,&config,1,&count)||count!=1)die("EGL config");
    const EGLint sa[]={EGL_WIDTH,32,EGL_HEIGHT,24,EGL_NONE},ctx[]={EGL_CONTEXT_CLIENT_VERSION,3,EGL_NONE};
    EGLSurface surface=eglCreatePbufferSurface(display,config,sa);
    if(!eglBindAPI(EGL_OPENGL_ES_API))die("bind API");
    EGLContext context=eglCreateContext(display,config,EGL_NO_CONTEXT,ctx);
    if(surface==EGL_NO_SURFACE||context==EGL_NO_CONTEXT||!eglMakeCurrent(display,surface,surface,context))die("current");
    printf("EGL %d.%d GL %s renderer %s\n",major,minor,glGetString(GL_VERSION),glGetString(GL_RENDERER));
    glDisable(GL_DITHER);
    unsigned char data[17*13*4];
    for(int y=0;y<13;y++)for(int x=0;x<17;x++){
        unsigned char a=(unsigned char)(64+(x*17+y*29)%192);
        size_t i=((size_t)y*17+x)*4;
        data[i]=(unsigned char)(((x*43+y*7)%256)*a/255);
        data[i+1]=(unsigned char)(((x*11+y*53)%256)*a/255);
        data[i+2]=(unsigned char)(((x+y)%2?255:20)*a/255);
        data[i+3]=a;
    }
    GLuint texture;glGenTextures(1,&texture);glBindTexture(GL_TEXTURE_2D,texture);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MIN_FILTER,GL_LINEAR);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MAG_FILTER,GL_LINEAR);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_S,GL_CLAMP_TO_EDGE);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_T,GL_CLAMP_TO_EDGE);
    glTexImage2D(GL_TEXTURE_2D,0,GL_RGBA8,17,13,0,GL_RGBA,GL_UNSIGNED_BYTE,data);
    GLuint p=program("texture_vertex_shader.glsl","texture_fragment_shader.glsl");
    scene(p,texture,argv[2],"mipmap-draw-linear.rgba",1000,1);
    glBindTexture(GL_TEXTURE_2D,texture);glGenerateMipmap(GL_TEXTURE_2D);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MIN_FILTER,GL_LINEAR_MIPMAP_LINEAR);
    if(glGetError()!=GL_NO_ERROR)die("source glGenerateMipmap");
    save_mips(argv[2],texture);
    scene(p,texture,argv[2],"mipmap-draw-lod0.rgba",0,0);
    scene(p,texture,argv[2],"mipmap-draw-lod1.rgba",1,0);
    scene(p,texture,argv[2],"mipmap-draw-unlimited.rgba",1000,0);
    glDeleteProgram(p);glDeleteTextures(1,&texture);
    eglMakeCurrent(display,EGL_NO_SURFACE,EGL_NO_SURFACE,EGL_NO_CONTEXT);
    eglDestroyContext(display,context);eglDestroySurface(display,surface);eglTerminate(display);
    return 0;
}
