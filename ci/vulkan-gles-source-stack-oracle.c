// SPDX-License-Identifier: BSD-3-Clause
// Actual source ancestors and rotated root backdrop capture, no CPU synthesis.
#define LAWN_GLES_PREFIX_EMBEDDED
#include "vulkan-gles-prefix-oracle.c"
#undef LAWN_GLES_PREFIX_EMBEDDED
static void quad_target(Target t, double x,double y,double w,double h,int turn,const GLfloat *uv) {
    double logical_w=turn%2?t.h:t.w,logical_h=turn%2?t.w:t.h;
    const double corners[][2]={{x,y},{x+w,y},{x,y+h},{x+w,y+h}};
    GLfloat pos[8];
    for(int i=0;i<4;i++){
        double a=corners[i][0]/logical_w,b=corners[i][1]/logical_h;
        double u=a,v=b;
        if(turn==1){u=b;v=1-a;}
        else if(turn==2){u=1-a;v=1-b;}
        else if(turn==3){u=1-b;v=a;}
        pos[i*2]=(float)(2*u-1);pos[i*2+1]=(float)(1-2*v);
    }
    const GLushort indices[]={0,1,2,2,1,3};
    glEnableVertexAttribArray(0);glVertexAttribPointer(0,2,GL_FLOAT,GL_FALSE,0,pos);
    if(uv){glEnableVertexAttribArray(1);glVertexAttribPointer(1,2,GL_FLOAT,GL_FALSE,0,uv);}
    glDrawElements(GL_TRIANGLES,6,GL_UNSIGNED_SHORT,indices);
    glDisableVertexAttribArray(0);if(uv)glDisableVertexAttribArray(1);
    if(glGetError()!=GL_NO_ERROR)die("source stack draw");
}
static void fill_target(GLuint p, Target target,double x,double y,double w,double h,
                         int turn,float r,float g,float b,float a) {
    glUseProgram(p);clips(p,0);glUniform4f(UNIFORM("uColor"),r*a,g*a,b*a,a);
    if(a<1){glEnable(GL_BLEND);glBlendFunc(GL_ONE,GL_ONE_MINUS_SRC_ALPHA);}
    else glDisable(GL_BLEND);
    quad_target(target,x,y,w,h,turn,NULL);glDisable(GL_BLEND);
}
static void draw_texture_target(GLuint p,Target out,Target in,double x,double y,double w,double h,
                                int turn,const GLfloat *uv) {
    glUseProgram(p);clips(p,0);
    glActiveTexture(GL_TEXTURE0);glBindTexture(GL_TEXTURE_2D,in.texture);
    glUniform1i(UNIFORM("uTexture"),0);glUniform1f(UNIFORM("uAlpha"),1);
    glUniform1f(UNIFORM("uSwizzle"),0);glUniform1f(UNIFORM("uHasAlpha"),1);
    glEnable(GL_BLEND);glBlendFunc(GL_ONE,GL_ONE_MINUS_SRC_ALPHA);
    quad_target(out,x,y,w,h,turn,uv);glDisable(GL_BLEND);glBindTexture(GL_TEXTURE_2D,0);
}
static void draw_mask(GLuint p,Target out,Target blurred,double x,double y,int turn){
    glUseProgram(p);clips(p,0);
    glActiveTexture(GL_TEXTURE0);glBindTexture(GL_TEXTURE_2D,blurred.texture);
    glUniform1i(UNIFORM("uTexture"),0);glUniform1i(UNIFORM("uShape"),1);
    glUniform4f(UNIFORM("uSampleRect"),(5.f/32)*11.f/64,(4.f/24)*8.f/64,(22.f/32)*11.f/64,(16.f/24)*8.f/64);
    glUniform2f(UNIFORM("uSize"),22,16);glUniform1f(UNIFORM("uRadius"),4);
    glUniform1f(UNIFORM("uOpacity"),.8f);glUniform1f(UNIFORM("uHasShape"),0);
    crop_clamp(p,11,8,64,64);
    glUniform1i(UNIFORM("uAuraCount"),0);glUniform1f(UNIFORM("uAuraSpread"),0);
    glUniform4f(UNIFORM("uFillTint"),.08f,.04f,.02f,.10f);
    glUniform1f(UNIFORM("uFillMode"),0);glUniform4f(UNIFORM("uFillColor"),0,0,0,0);
    const GLfloat uv[]={0,0,1,0,0,1,1,1};
    glEnable(GL_BLEND);glBlendFunc(GL_ONE,GL_ONE_MINUS_SRC_ALPHA);
    quad_target(out,x,y,22,16,turn,uv);glDisable(GL_BLEND);glBindTexture(GL_TEXTURE_2D,0);
}
static void stack(const char *out,Kernel kh,Kernel kv,int rotated) {
    int turn=rotated?1:0;
    Target root=target(rotated?24:32,rotated?32:24,NULL),capture=target(64,64,NULL),
        h=target(64,64,NULL),v=target(64,64,NULL);
    GLuint solid=program("color_vertex_shader.glsl","color_fragment_shader.glsl"),
      tex=program("texture_vertex_shader.glsl","texture_fragment_shader.glsl"),
      blur=plain_program("blur_fragment_shader.glsl"),
      mask=program("texture_vertex_shader.glsl","blur_mask_fragment_shader.glsl");
    bind_target(root);glClearColor(16.f/255,32.f/255,64.f/255,1);glClear(GL_COLOR_BUFFER_BIT);
    fill_target(solid,root,0,0,13,12,turn,1,0,0,1);
    fill_target(solid,root,10,8,12,10,turn,0,1,0,.5f);
    fill_target(solid,root,20,0,12,8,turn,0,0,1,1);
    save_target(root,out,rotated?"prefix-rotated-source.rgba":"prefix-nested-source.rgba");
    bind_target(capture);glClearColor(0,0,0,0);glClear(GL_COLOR_BUFFER_BIT);
    Target child={0};
    const GLfloat fbo_uv[]={0,1,1,1,0,0,1,0};
    if(rotated){
        // Exact BackdropCapture transformed source: copy physical source
        // into independent 24x32 texture, draw it turned upright, then reduce.
        Target copied=target(24,32,NULL);
        bind_target(root);glBindTexture(GL_TEXTURE_2D,copied.texture);
        glCopyTexSubImage2D(GL_TEXTURE_2D,0,0,0,0,0,24,32);
        if(glGetError()!=GL_NO_ERROR)die("rotated root physical copy");
        bind_target(capture);
        // Physical bottom-left maps upright top-left for source transform1.
        const GLfloat upright[]={0,0,0,1,1,0,1,1};
        draw_texture_target(tex,capture,copied,0,0,11,8,0,upright);
        free_target(copied);
    }else{
        // Original first root reduced blit, then child source texture over it.
        glBindFramebuffer(GL_READ_FRAMEBUFFER,root.fbo);glBindFramebuffer(GL_DRAW_FRAMEBUFFER,capture.fbo);
        glBlitFramebuffer(0,0,32,24,0,56,11,64,GL_COLOR_BUFFER_BIT,GL_LINEAR);
        glBindFramebuffer(GL_FRAMEBUFFER,capture.fbo);
        if(glGetError()!=GL_NO_ERROR)die("root ancestor blit");
        child=target(22,16,NULL);bind_target(child);glClearColor(0,0,0,0);glClear(GL_COLOR_BUFFER_BIT);
        fill_target(solid,child,3,2,7,5,0,0,0,1,.5f);
        save_target(child,out,"prefix-nested-child-before.rgba");
        bind_target(capture);
        // Child content exact (0,0,22,16), logical offset(5,4)
        // scaled by reduced/coverage; original draw_texture_f alpha over.
        draw_texture_target(tex,capture,child,5.*11/32,4.*8/24,22.*11/32,16.*8/24,0,fbo_uv);
    }
    save_target(capture,out,rotated?"prefix-rotated-capture.rgba":"prefix-nested-capture.rgba");
    filter_prefix(blur,capture,h,kh,11,8,1);filter_prefix(blur,h,v,kv,11,8,0);
    save_target(v,out,rotated?"prefix-rotated-blurred.rgba":"prefix-nested-blurred.rgba");
    if(rotated){bind_target(root);draw_mask(mask,root,v,5,4,turn);}
    else{
        bind_target(child);draw_mask(mask,child,v,0,0,0);
        save_target(child,out,"prefix-nested-child-after.rgba");
        bind_target(root);draw_texture_target(tex,root,child,5,4,22,16,0,fbo_uv);
        free_target(child);
    }
    save_target(root,out,rotated?"prefix-rotated-before-foreground.rgba":"prefix-nested-before-foreground.rgba");
    fill_target(solid,root,12,10,3,3,turn,1,0,1,1);
    save_target(root,out,rotated?"prefix-rotated-final.rgba":"prefix-nested-final.rgba");
    glDeleteProgram(solid);glDeleteProgram(tex);glDeleteProgram(blur);glDeleteProgram(mask);
    free_target(v);free_target(h);free_target(capture);free_target(root);
}
int main(int argc,char **argv){
    if(argc!=4){fprintf(stderr,"usage: %s shader-directory kernel.txt output-directory\n",argv[0]);return 2;}
    directory=argv[1];EGLDisplay display=eglGetDisplay(EGL_DEFAULT_DISPLAY);EGLint major,minor;
    if(display==EGL_NO_DISPLAY||!eglInitialize(display,&major,&minor))die("EGL initialize");
    const EGLint ca[]={EGL_SURFACE_TYPE,EGL_PBUFFER_BIT,EGL_RENDERABLE_TYPE,EGL_OPENGL_ES3_BIT,
      EGL_RED_SIZE,8,EGL_GREEN_SIZE,8,EGL_BLUE_SIZE,8,EGL_ALPHA_SIZE,8,EGL_NONE};
    EGLConfig config;EGLint count;if(!eglChooseConfig(display,ca,&config,1,&count)||count!=1)die("EGL config");
    const EGLint sa[]={EGL_WIDTH,WIDTH,EGL_HEIGHT,HEIGHT,EGL_NONE},ctx[]={EGL_CONTEXT_CLIENT_VERSION,3,EGL_NONE};
    EGLSurface surface=eglCreatePbufferSurface(display,config,sa);
    if(!eglBindAPI(EGL_OPENGL_ES_API))die("bind API");
    EGLContext context=eglCreateContext(display,config,EGL_NO_CONTEXT,ctx);
    if(surface==EGL_NO_SURFACE||context==EGL_NO_CONTEXT||!eglMakeCurrent(display,surface,surface,context))die("current");
    printf("EGL %d.%d GL %s renderer %s\n",major,minor,glGetString(GL_VERSION),glGetString(GL_RENDERER));
    glDisable(GL_DITHER);FILE *file=fopen(argv[2],"r");if(!file)die("kernel file");
    Kernel kh={0},kv={0};read_kernel(file,&kh);read_kernel(file,&kv);fclose(file);
    stack(argv[3],kh,kv,0);stack(argv[3],kh,kv,1);
    eglMakeCurrent(display,EGL_NO_SURFACE,EGL_NO_SURFACE,EGL_NO_CONTEXT);
    eglDestroyContext(display,context);eglDestroySurface(display,surface);eglTerminate(display);
    return 0;
}
