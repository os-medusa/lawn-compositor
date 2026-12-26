// SPDX-License-Identifier: BSD-3-Clause
// Actual source root prefix with source frost four passes and two clipped items.
#define LAWN_GLES_PREFIX_EMBEDDED
#include "vulkan-gles-prefix-oracle.c"
#undef LAWN_GLES_PREFIX_EMBEDDED
static void reduce(GLuint p, Target input,Target output,Kernel k,int horizontal) {
    bind_target(output);glDisable(GL_BLEND);glClearColor(0,0,0,0);glClear(GL_COLOR_BUFFER_BIT);
    kernel_uniforms(p,k,horizontal?1.f/input.w:0.f,horizontal?0.f:1.f/input.h);
    crop_clamp(p,input.w,input.h,input.w,input.h);
    glActiveTexture(GL_TEXTURE0);glBindTexture(GL_TEXTURE_2D,input.texture);
    shadow_quad(output,0,0,output.w,output.h,1,1);
    glBindTexture(GL_TEXTURE_2D,0);
}
static void sample_rect32(GLuint p,float x,float y,float w,float h) {
    glUniform4f(UNIFORM("uSampleRect"),x/32,y/24,w/32,h/24);
}
static void glass_material(GLuint p) {
    glUniform2f(UNIFORM("uCoverage"),32,24);glUniform2f(UNIFORM("uSampleLimit"),1,1);
    glUniform1f(UNIFORM("uBevel"),14);glUniform1f(UNIFORM("uDepth"),16);
    glUniform1f(UNIFORM("uEta"),1.f/1.7f);glUniform1f(UNIFORM("uProfile"),2.5f);
    glUniform1f(UNIFORM("uDisplacement"),36);glUniform1f(UNIFORM("uChroma"),.05f);
    float a=(float)(50.*3.14159265358979323846/180.),x=cosf(a),y=sinf(a);
    float l=sqrtf(x*x+y*y+.38f*.38f);
    glUniform3f(UNIFORM("uLight"),x/l,y/l,.38f/l);
    glUniform3f(UNIFORM("uSpecular"),0,42,0);glUniform2f(UNIFORM("uAmbient"),0,4);
    glUniform1f(UNIFORM("uSaturation"),1);glUniform2f(UNIFORM("uRim"),0,1);
    glUniform1f(UNIFORM("uRimReflects"),0);glUniform4f(UNIFORM("uTint"),1,1,1,.12f);
}
static void item(GLuint p, float x,float y,float w,float h,float radius,float opacity,int circular) {
    clips(p,0);glUniform1i(UNIFORM("uClipCount"),1);
    GLfloat rect[]={x,y,w,h},r[]={radius,radius};
    glUniform4fv(UNIFORM("uClips[0]"),1,rect);glUniform2fv(UNIFORM("uClipRadii[0]"),1,r);
    glUniform1f(UNIFORM("uContinuousCorners"),circular?0:1);
    sample_rect32(p,x,y,w,h);glUniform2f(UNIFORM("uSize"),w,h);
    glUniform1f(UNIFORM("uRadius"),radius);glUniform1f(UNIFORM("uOpacity"),opacity);
    glUniform4f(UNIFORM("uLens"),0,0,w,h);quad(x,y,w,h,1);
}
static void frost(const char *out,Kernel pre,Kernel residual,Kernel ordinary) {
    Target root=target(32,24,NULL),capture=target(32,24,NULL),normalh=target(32,24,NULL),
      normalv=target(32,24,NULL),wide=target(16,24,NULL),small=target(16,12,NULL),
      temp=target(16,12,NULL),result=target(16,12,NULL);
    GLuint solid=program("color_vertex_shader.glsl","color_fragment_shader.glsl"),
      blur=plain_program("blur_fragment_shader.glsl"),
      p=program("texture_vertex_shader.glsl","blur_mask_fragment_shader.glsl");
    bind_target(root);glClearColor(16.f/255,32.f/255,64.f/255,1);glClear(GL_COLOR_BUFFER_BIT);
    fill(solid,0,0,13,12,1,0,0,1,0);fill(solid,10,8,12,10,0,1,0,.5f,0);
    fill(solid,20,0,12,8,0,0,1,1,0);
    glBindFramebuffer(GL_READ_FRAMEBUFFER,root.fbo);glBindFramebuffer(GL_DRAW_FRAMEBUFFER,capture.fbo);
    glBlitFramebuffer(0,0,32,24,0,0,32,24,GL_COLOR_BUFFER_BIT,GL_NEAREST);
    glBindFramebuffer(GL_FRAMEBUFFER,capture.fbo);
    if(glGetError()!=GL_NO_ERROR)die("frost actual prefix blit");
    // Ordinary blur result is produced even though both items read aura frost.
    reduce(blur,capture,normalh,ordinary,1);reduce(blur,normalh,normalv,ordinary,0);
    // Source blur_frost: factor=max(2,ceil(7/6))=2, prefilter=1,
    // residual=sqrt(49-1)/2. 4 passes, input is fresh captured prefix.
    reduce(blur,capture,wide,pre,1);reduce(blur,wide,small,pre,0);
    reduce(blur,small,temp,residual,1);reduce(blur,temp,result,residual,0);
    save_target(wide,out,"prefix-frost-wide.rgba");save_target(small,out,"prefix-frost-reduced.rgba");
    save_target(result,out,"prefix-frost-result.rgba");
    bind_target(root);glUseProgram(p);clips(p,0);
    glActiveTexture(GL_TEXTURE0);glBindTexture(GL_TEXTURE_2D,result.texture);
    glUniform1i(UNIFORM("uTexture"),0);glUniform1i(UNIFORM("uShape"),1);
    sample_rect32(p,5,4,22,16);glUniform2f(UNIFORM("uSize"),22,16);
    glUniform1f(UNIFORM("uRadius"),0);glUniform1f(UNIFORM("uOpacity"),.8f);
    glUniform1f(UNIFORM("uHasShape"),0);crop_clamp(p,16,12,16,12);
    glUniform4f(UNIFORM("uFillTint"),.3f*.25f,.15f*.25f,.1f*.25f,.25f);
    glUniform1f(UNIFORM("uFillMode"),0);glUniform4f(UNIFORM("uFillColor"),0,0,0,0);
    // item0 visible (7,6,8,9); item1 clipped visible (17,10,6,6).
    GLfloat rects[]={2,2,8,9,12,6,6,6}, params[]={3,.9f*.75f,3,.55f*.75f};
    glUniform1i(UNIFORM("uAuraCount"),2);glUniform1f(UNIFORM("uAuraSpread"),3);
    glUniform4fv(UNIFORM("uAuraRects[0]"),2,rects);glUniform2fv(UNIFORM("uAuraParams[0]"),2,params);
    glEnable(GL_BLEND);glBlendFunc(GL_ONE,GL_ONE_MINUS_SRC_ALPHA);quad(5,4,22,16,1);
    save_target(root,out,"prefix-frost-aura.rgba");
    glDeleteProgram(p);p=program("texture_vertex_shader.glsl","glass_fragment_shader.glsl");
    glUseProgram(p);glUniform1i(UNIFORM("uTexture"),0);glUniform1i(UNIFORM("uShape"),1);
    glUniform1f(UNIFORM("uHasShape"),0);crop_clamp(p,16,12,16,12);
    glUniform2f(UNIFORM("uBackdropSize"),16,12);glass_material(p);
    glEnable(GL_SCISSOR_TEST);glScissor(0,0,32,24);
    item(p,7,6,8,9,3,.8f*.9f,0);
    glScissor(17,24-10-6,6,6);
    item(p,16,9,8,8,4,.8f*.55f,1);
    glDisable(GL_SCISSOR_TEST);glDisable(GL_BLEND);
    save_target(root,out,"prefix-frost-before-foreground.rgba");
    fill(solid,12,10,3,3,1,0,1,1,0);save_target(root,out,"prefix-frost-final.rgba");
    glBindTexture(GL_TEXTURE_2D,0);glDeleteProgram(p);glDeleteProgram(solid);glDeleteProgram(blur);
    free_target(result);free_target(temp);free_target(small);free_target(wide);
    free_target(normalv);free_target(normalh);free_target(capture);free_target(root);
}
int main(int argc,char **argv) {
    if(argc!=4){fprintf(stderr,"usage: %s shader-directory kernels.txt output-directory\n",argv[0]);return 2;}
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
    glDisable(GL_DITHER);
    FILE *file=fopen(argv[2],"r");if(!file)die("kernel file");
    Kernel pre={0},residual={0},ordinary={0};
    read_kernel(file,&pre);read_kernel(file,&residual);read_kernel(file,&ordinary);fclose(file);
    frost(argv[3],pre,residual,ordinary);
    eglMakeCurrent(display,EGL_NO_SURFACE,EGL_NO_SURFACE,EGL_NO_CONTEXT);
    eglDestroyContext(display,context);eglDestroySurface(display,surface);eglTerminate(display);
}
