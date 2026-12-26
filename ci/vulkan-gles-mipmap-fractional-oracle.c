// SPDX-License-Identifier: BSD-3-Clause
// Source fractional render_to_texture content rectangle, actual GL mipmaps.
#include <GLES3/gl3.h>
#define LAWN_GLES_NESTED_EMBEDDED
#include "vulkan-gles-nested-oracle.c"
#undef LAWN_GLES_NESTED_EMBEDDED
static GLuint source_texture(void) {
    unsigned char data[17*13*4];
    for(int y=0;y<13;y++)for(int x=0;x<17;x++){
        unsigned char a=(unsigned char)(64+(x*17+y*29)%192);
        size_t i=((size_t)y*17+x)*4;
        data[i]=(unsigned char)(((x*43+y*7)%256)*a/255);
        data[i+1]=(unsigned char)(((x*11+y*53)%256)*a/255);
        data[i+2]=(unsigned char)(((x+y)%2?255:20)*a/255);
        data[i+3]=a;
    }
    GLuint t;glGenTextures(1,&t);glBindTexture(GL_TEXTURE_2D,t);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MIN_FILTER,GL_LINEAR);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MAG_FILTER,GL_LINEAR);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_S,GL_CLAMP_TO_EDGE);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_T,GL_CLAMP_TO_EDGE);
    glTexImage2D(GL_TEXTURE_2D,0,GL_RGBA8,17,13,0,GL_RGBA,GL_UNSIGNED_BYTE,data);
    return t;
}
static void mapped(GLuint p,Target output,GLuint t,float x,float y,float w,float h,
                   const GLfloat *uv,float alpha){
    glUseProgram(p);clips(p,0);glActiveTexture(GL_TEXTURE0);glBindTexture(GL_TEXTURE_2D,t);
    glUniform1i(UNIFORM("uTexture"),0);glUniform1f(UNIFORM("uAlpha"),alpha);
    glUniform1f(UNIFORM("uSwizzle"),0);glUniform1f(UNIFORM("uHasAlpha"),1);
    glEnable(GL_BLEND);glBlendFunc(GL_ONE,GL_ONE_MINUS_SRC_ALPHA);
    draw(output,x,y,w,h,uv);glDisable(GL_BLEND);
}
int main(int argc,char **argv){
    if(argc!=3){fprintf(stderr,"usage: %s shader-dir output-dir\n",argv[0]);return 2;}
    directory=argv[1];EGLDisplay display=eglGetDisplay(EGL_DEFAULT_DISPLAY);EGLint major,minor;
    if(display==EGL_NO_DISPLAY||!eglInitialize(display,&major,&minor))die("EGL initialize");
    const EGLint ca[]={EGL_SURFACE_TYPE,EGL_PBUFFER_BIT,EGL_RENDERABLE_TYPE,EGL_OPENGL_ES3_BIT,
      EGL_RED_SIZE,8,EGL_GREEN_SIZE,8,EGL_BLUE_SIZE,8,EGL_ALPHA_SIZE,8,EGL_NONE};
    EGLConfig config;EGLint count;if(!eglChooseConfig(display,ca,&config,1,&count)||count!=1)die("EGL config");
    const EGLint sa[]={EGL_WIDTH,27,EGL_HEIGHT,21,EGL_NONE},ctx[]={EGL_CONTEXT_CLIENT_VERSION,3,EGL_NONE};
    EGLSurface surface=eglCreatePbufferSurface(display,config,sa);
    if(!eglBindAPI(EGL_OPENGL_ES_API))die("bind API");
    EGLContext context=eglCreateContext(display,config,EGL_NO_CONTEXT,ctx);
    if(surface==EGL_NO_SURFACE||context==EGL_NO_CONTEXT||!eglMakeCurrent(display,surface,surface,context))die("current");
    printf("EGL %d.%d GL %s renderer %s\n",major,minor,glGetString(GL_VERSION),glGetString(GL_RENDERER));
    glDisable(GL_DITHER);
    GLuint texture=source_texture(),p=program("texture_vertex_shader.glsl","texture_fragment_shader.glsl");
    Target root=target(27,21),child=target(18,13);
    // Source logical viewport0,0,18,14 scale1.5; child logical bounds1,1,11,8.
    // Device bounds(1.5,1.5,16.5,12), enclosing origin(1,1), allocation
    // ceil(width*scale)+1=18 and ceil(height*scale)+1=13. Exact child valid
    // content(.5,.5,16.5,12), actual transparent fractional padding retained.
    bind_target(child);glClearColor(0,0,0,0);glClear(GL_COLOR_BUFFER_BIT);
    const GLfloat input_uv[]={0,0,1,0,0,1,1,1};
    mapped(p,child,texture,.5f,.5f,16.5f,12.f,input_uv,1.);
    save(child,argv[2],"mipmap-fractional-base.rgba");
    glBindTexture(GL_TEXTURE_2D,child.texture);glGenerateMipmap(GL_TEXTURE_2D);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MIN_FILTER,GL_LINEAR_MIPMAP_LINEAR);
    if(glGetError()!=GL_NO_ERROR)die("fractional actual mip generation");
    // FBO texture's source GL mapping uses exact fractional valid rectangle
    // and inverted V. Source coordinates for output sampling remain logical.
    float l=(float)(.5/18),r=(float)(17./18),t=(float)(1.-.5/13),b=(float)(1.-12.5/13);
    const GLfloat uv[]={l,t,r,t,l,b,r,b};
    bind_target(root);glClearColor(16.f/255,32.f/255,64.f/255,1);glClear(GL_COLOR_BUFFER_BIT);
    glBindTexture(GL_TEXTURE_2D,child.texture);glTexParameterf(GL_TEXTURE_2D,GL_TEXTURE_MAX_LOD,0);
    mapped(p,root,child.texture,1.5f,1.5f,7.5f,6.f,uv,.8f);
    glTexParameterf(GL_TEXTURE_2D,GL_TEXTURE_MAX_LOD,1);
    mapped(p,root,child.texture,10.5f,1.5f,7.5f,6.f,uv,.8f);
    glTexParameterf(GL_TEXTURE_2D,GL_TEXTURE_MAX_LOD,1000);
    mapped(p,root,child.texture,1.5f,10.5f,7.5f,6.f,uv,.8f);
    save(root,argv[2],"mipmap-fractional-final.rgba");
    glBindTexture(GL_TEXTURE_2D,0);glDeleteProgram(p);glDeleteTextures(1,&texture);dispose(child);dispose(root);
    eglMakeCurrent(display,EGL_NO_SURFACE,EGL_NO_SURFACE,EGL_NO_CONTEXT);
    eglDestroyContext(display,context);eglDestroySurface(display,surface);eglTerminate(display);
    return 0;
}
