// SPDX-License-Identifier: BSD-3-Clause
// Actual source GL per-draw LOD and content version ordering.
#define LAWN_GLES_MIPMAP_EMBEDDED
#include "vulkan-gles-mipmap-oracle.c"
#undef LAWN_GLES_MIPMAP_EMBEDDED
static void pixels(unsigned char *data,int version){
    for(int y=0;y<13;y++)for(int x=0;x<17;x++){
        unsigned char a=(unsigned char)(64+(x*17+y*29)%192);
        size_t i=((size_t)y*17+x)*4;
        unsigned char r=(unsigned char)(((x*43+y*7)%256)*a/255);
        unsigned char g=(unsigned char)(((x*11+y*53)%256)*a/255);
        unsigned char b=(unsigned char)(((x+y)%2?255:20)*a/255);
        data[i]=version?b:r;data[i+1]=version?r:g;data[i+2]=version?g:b;data[i+3]=a;
    }
}
static void draw_one(GLuint p,GLuint t,float x,float y,float lod,int linear){
    glUseProgram(p);clips(p,0);glActiveTexture(GL_TEXTURE0);glBindTexture(GL_TEXTURE_2D,t);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MIN_FILTER,linear?GL_LINEAR:GL_LINEAR_MIPMAP_LINEAR);
    glTexParameterf(GL_TEXTURE_2D,GL_TEXTURE_MAX_LOD,lod);
    glUniform1i(UNIFORM("uTexture"),0);glUniform1f(UNIFORM("uAlpha"),.8f);
    glUniform1f(UNIFORM("uSwizzle"),0);glUniform1f(UNIFORM("uHasAlpha"),1);
    glEnable(GL_BLEND);glBlendFunc(GL_ONE,GL_ONE_MINUS_SRC_ALPHA);
    quad(x,y,5,4,1);glDisable(GL_BLEND);
}
static void snapshot(GLuint p,GLuint texture,const char *out,float corner,const char *name){
    GLuint target,fbo;glGenTextures(1,&target);glBindTexture(GL_TEXTURE_2D,target);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MIN_FILTER,GL_LINEAR);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MAG_FILTER,GL_LINEAR);
    glTexImage2D(GL_TEXTURE_2D,0,GL_RGBA8,5,4,0,GL_RGBA,GL_UNSIGNED_BYTE,NULL);
    glGenFramebuffers(1,&fbo);glBindFramebuffer(GL_FRAMEBUFFER,fbo);
    glFramebufferTexture2D(GL_FRAMEBUFFER,GL_COLOR_ATTACHMENT0,GL_TEXTURE_2D,target,0);
    if(glCheckFramebufferStatus(GL_FRAMEBUFFER)!=GL_FRAMEBUFFER_COMPLETE)die("snapshot FBO");
    glViewport(0,0,5,4);glClearColor(0,0,0,0);glClear(GL_COLOR_BUFFER_BIT);
    glUseProgram(p);clips(p,0);
    glUniform4f(UNIFORM("uViewportRect"),0,0,5,4);
    // Existing animation snapshot paints body rounded clip in private local
    // target, uses source max LOD=floor(log2(min(17/5,13/4)))=1.
    const GLfloat bounds[]={0,0,5,4},radius[]={corner,corner};
    glUniform1i(UNIFORM("uClipCount"),1);
    glUniform4fv(UNIFORM("uClips[0]"),1,bounds);glUniform2fv(UNIFORM("uClipRadii[0]"),1,radius);
    glActiveTexture(GL_TEXTURE0);glBindTexture(GL_TEXTURE_2D,texture);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MIN_FILTER,GL_LINEAR_MIPMAP_LINEAR);
    glTexParameterf(GL_TEXTURE_2D,GL_TEXTURE_MAX_LOD,1.f);
    glUniform1i(UNIFORM("uTexture"),0);glUniform1f(UNIFORM("uAlpha"),1);
    glUniform1f(UNIFORM("uSwizzle"),0);glUniform1f(UNIFORM("uHasAlpha"),1);
    const GLfloat pos[]={-1,1,1,1,-1,-1,1,-1},uv[]={0,0,1,0,0,1,1,1};
    const GLushort indices[]={0,1,2,2,1,3};
    glEnable(GL_BLEND);glBlendFunc(GL_ONE,GL_ONE_MINUS_SRC_ALPHA);
    glEnableVertexAttribArray(0);glEnableVertexAttribArray(1);
    glVertexAttribPointer(0,2,GL_FLOAT,GL_FALSE,0,pos);glVertexAttribPointer(1,2,GL_FLOAT,GL_FALSE,0,uv);
    glDrawElements(GL_TRIANGLES,6,GL_UNSIGNED_SHORT,indices);
    glDisableVertexAttribArray(0);glDisableVertexAttribArray(1);glDisable(GL_BLEND);
    glTexParameterf(GL_TEXTURE_2D,GL_TEXTURE_MAX_LOD,1000.f);
    unsigned char pixels[5*4*4];glReadPixels(0,0,5,4,GL_RGBA,GL_UNSIGNED_BYTE,pixels);
    if(glGetError()!=GL_NO_ERROR)die("mip private snapshot");
    write_image(out,name,5,4,pixels,1);
    glBindFramebuffer(GL_FRAMEBUFFER,0);glDeleteFramebuffers(1,&fbo);glDeleteTextures(1,&target);
}
int main(int argc,char **argv){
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
    unsigned char data[17*13*4];pixels(data,0);
    GLuint t;glGenTextures(1,&t);glBindTexture(GL_TEXTURE_2D,t);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MIN_FILTER,GL_LINEAR);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MAG_FILTER,GL_LINEAR);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_S,GL_CLAMP_TO_EDGE);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_T,GL_CLAMP_TO_EDGE);
    glTexImage2D(GL_TEXTURE_2D,0,GL_RGBA8,17,13,0,GL_RGBA,GL_UNSIGNED_BYTE,data);
    glGenerateMipmap(GL_TEXTURE_2D);
    GLuint p=program("texture_vertex_shader.glsl","texture_fragment_shader.glsl");
    glViewport(0,0,32,24);glClearColor(16.f/255,32.f/255,64.f/255,1);glClear(GL_COLOR_BUFFER_BIT);
    draw_one(p,t,2,2,0,0);draw_one(p,t,10,2,1,0);draw_one(p,t,18,2,1000,0);
    // Source snapshot's private FBO occurs between earlier and later parent
    // draws; actual GL state returns to the same parent attachment.
    snapshot(p,t,argv[2],1.f,"mipmap-private-lod1.rgba");
    snapshot(p,t,argv[2],0.f,"mipmap-private-lod1-square.rgba");glViewport(0,0,32,24);
    pixels(data,1);glBindTexture(GL_TEXTURE_2D,t);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MIN_FILTER,GL_LINEAR);
    glTexSubImage2D(GL_TEXTURE_2D,0,0,0,17,13,GL_RGBA,GL_UNSIGNED_BYTE,data);
    draw_one(p,t,2,10,1000,1);
    glGenerateMipmap(GL_TEXTURE_2D);
    draw_one(p,t,10,10,1000,0);draw_one(p,t,18,10,0,0);
    unsigned char scene[32*24*4];glReadPixels(0,0,32,24,GL_RGBA,GL_UNSIGNED_BYTE,scene);
    if(glGetError()!=GL_NO_ERROR)die("ordered mip scene");
    write_image(argv[2],"mipmap-ordered-versions.rgba",32,24,scene,1);
    glDeleteProgram(p);glDeleteTextures(1,&t);
    eglMakeCurrent(display,EGL_NO_SURFACE,EGL_NO_SURFACE,EGL_NO_CONTEXT);
    eglDestroyContext(display,context);eglDestroySurface(display,surface);eglTerminate(display);
    return 0;
}
