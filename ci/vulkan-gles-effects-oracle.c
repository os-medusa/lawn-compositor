// SPDX-License-Identifier: BSD-3-Clause
// Real GLES source effect oracle. Share the first test's exact shader compile
// and source loading helpers, not any substitute drawing implementation.
#define main lawn_gles_primitive_oracle
#include "vulkan-gles-oracle.c"
#undef main

typedef struct { GLuint texture, fbo; int w,h; } Target;
typedef struct { float center; int count; float taps[30]; } Kernel;

static GLuint plain_program(const char *fragment_name) {
    char *vertex = read_source("texture_vertex_shader.glsl");
    char *fragment = read_source(fragment_name);
    const char *vs[] = {vertex}, *fs[] = {fragment};
    GLuint vert = shader(GL_VERTEX_SHADER,1,vs), frag = shader(GL_FRAGMENT_SHADER,1,fs);
    GLuint result = glCreateProgram();
    glAttachShader(result,vert); glAttachShader(result,frag);
    glBindAttribLocation(result,0,"aPosition"); glBindAttribLocation(result,1,"aTexCoord");
    glLinkProgram(result);
    GLint ok; glGetProgramiv(result,GL_LINK_STATUS,&ok);
    if (!ok) {
        GLchar message[8192]; glGetProgramInfoLog(result,sizeof(message),NULL,message);
        fprintf(stderr,"%s\n",message);die("effect link");
    }
    glDeleteShader(vert);glDeleteShader(frag);
    free(vertex);free(fragment);
    return result;
}
static GLuint texture(int w,int h,const GLubyte *data) {
    GLuint t;glGenTextures(1,&t);glBindTexture(GL_TEXTURE_2D,t);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MIN_FILTER,GL_LINEAR);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MAG_FILTER,GL_LINEAR);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_S,GL_CLAMP_TO_EDGE);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_T,GL_CLAMP_TO_EDGE);
    glTexImage2D(GL_TEXTURE_2D,0,GL_RGBA,w,h,0,GL_RGBA,GL_UNSIGNED_BYTE,data);
    if(glGetError()!=GL_NO_ERROR)die("effect texture");
    return t;
}
static Target target(int w,int h,const GLubyte *data) {
    Target t={ .texture=texture(w,h,data), .w=w, .h=h };
    glGenFramebuffers(1,&t.fbo);glBindFramebuffer(GL_FRAMEBUFFER,t.fbo);
    glFramebufferTexture2D(GL_FRAMEBUFFER,GL_COLOR_ATTACHMENT0,GL_TEXTURE_2D,t.texture,0);
    if(glCheckFramebufferStatus(GL_FRAMEBUFFER)!=GL_FRAMEBUFFER_COMPLETE)die("effect framebuffer");
    return t;
}
static void bind_target(Target t) {
    glBindFramebuffer(GL_FRAMEBUFFER,t.fbo);glViewport(0,0,t.w,t.h);
}
static void free_target(Target t) {
    glDeleteFramebuffers(1,&t.fbo);glDeleteTextures(1,&t.texture);
}
static void save_target(Target target,const char *directory,const char *name) {
    bind_target(target);
    size_t row=(size_t)target.w*4;
    GLubyte *pixels=malloc(row*(size_t)target.h);if(!pixels)die("effect read allocation");
    glReadPixels(0,0,target.w,target.h,GL_RGBA,GL_UNSIGNED_BYTE,pixels);
    if(glGetError()!=GL_NO_ERROR)die("effect readback");
    char path[4096];int n=snprintf(path,sizeof(path),"%s/%s",directory,name);
    if(n<0||(size_t)n>=sizeof(path))die("effect output path");
    FILE *out=fopen(path,"wb");if(!out)die("effect output open");
    // Canonical top-left row-major output for comparison with Vulkan image.
    for(int y=target.h-1;y>=0;y--)
        if(fwrite(pixels+(size_t)y*row,1,row,out)!=row)die("effect output write");
    if(fclose(out))die("effect output close");
    free(pixels);
}
// Mirrors the existing DropShadow::draw coordinate interface. Rect Y is
// framebuffer-bottom origin because the GLES source uses its FBO texture
// without flipping; Vulkan must account for the odd downsample excess there.
static void shadow_quad(Target output,float x,float y,float w,float h,float s,float t) {
    GLfloat x0=2*x/output.w-1,x1=2*(x+w)/output.w-1;
    GLfloat y0=2*y/output.h-1,y1=2*(y+h)/output.h-1;
    GLfloat xy[]={x0,y0,x1,y0,x0,y1,x1,y1};
    GLfloat uv[]={0,0,s,0,0,t,s,t};
    glEnableVertexAttribArray(0);glEnableVertexAttribArray(1);
    glVertexAttribPointer(0,2,GL_FLOAT,GL_FALSE,0,xy);
    glVertexAttribPointer(1,2,GL_FLOAT,GL_FALSE,0,uv);
    glDrawArrays(GL_TRIANGLE_STRIP,0,4);
    glDisableVertexAttribArray(0);glDisableVertexAttribArray(1);
    if(glGetError()!=GL_NO_ERROR)die("effect draw");
}
static void kernel_uniforms(GLuint p,Kernel k,float dx,float dy) {
    glUseProgram(p);
    glUniform1i(UNIFORM("uTexture"),0);
    glUniform2f(UNIFORM("uStep"),dx,dy);
    glUniform1f(UNIFORM("uCenterWeight"),k.center);
    glUniform1i(UNIFORM("uTapCount"),k.count);
    if(k.count)glUniform2fv(UNIFORM("uTaps[0]"),k.count,k.taps);
    glUniform4f(UNIFORM("uClamp"),0,0,1,1);
}
static void draw_blur(GLuint p,Target input,Target output,Kernel k,float dx,float dy,
                      float x,float y,float w,float h,float s,float t) {
    bind_target(output);kernel_uniforms(p,k,dx,dy);
    glActiveTexture(GL_TEXTURE0);glBindTexture(GL_TEXTURE_2D,input.texture);
    shadow_quad(output,x,y,w,h,s,t);glBindTexture(GL_TEXTURE_2D,0);
}
static void read_kernel(FILE *file,Kernel *k) {
    if(fscanf(file,"%f %d",&k->center,&k->count)!=2||k->count<0||k->count>15)
        die("invalid exact kernel record");
    for(int i=0;i<k->count*2;i++)if(fscanf(file,"%f",&k->taps[i])!=1)die("kernel tap");
}
static void shadow(const char *out,const char *kernel_file) {
    FILE *file=fopen(kernel_file,"r");if(!file)die("kernel file");
    Kernel small={0},large={0},identity={.center=1};
    read_kernel(file,&small);read_kernel(file,&large);fclose(file);
    GLuint program=plain_program("blur_fragment_shader.glsl");
    const int w=13,h=9,half_w=7,half_h=5;
    GLubyte caster[13*9*4]={0};
    // Asymmetric premultiplied black caster in top-left coordinates, then
    // store bottom-up like an actual GLES FBO. Its partial edge exercises
    // subtracting caster alpha rather than color-keying.
    for(int y=1;y<6;y++)for(int x=3;x<9;x++){
        if(x==3&&y==1)continue;
        caster[((h-1-y)*w+x)*4+3]=(x==3||y==5)?128:255;
    }
    Target original=target(w,h,caster),reduced=target(half_w,half_h,NULL);
    Target small_h=target(w,h,NULL),small_v=target(w,h,NULL);
    Target large_h=target(half_w,half_h,NULL),large_v=target(half_w,half_h,NULL);
    Target final=target(w,h,NULL);
    glDisable(GL_BLEND);
    draw_blur(program,original,reduced,identity,0,0,0,0,half_w,half_h,
              2.f*half_w/w,2.f*half_h/h);
    draw_blur(program,original,small_h,small,1.f/w,0,0,0,w,h,1,1);
    draw_blur(program,small_h,small_v,small,0,1.f/h,0,0,w,h,1,1);
    draw_blur(program,reduced,large_h,large,1.f/half_w,0,0,0,half_w,half_h,1,1);
    draw_blur(program,large_h,large_v,large,0,1.f/half_h,0,0,half_w,half_h,1,1);
    bind_target(final);glClearColor(0,0,0,0);glClear(GL_COLOR_BUFFER_BIT);
    glEnable(GL_BLEND);glBlendFunc(GL_ONE,GL_ONE_MINUS_SRC_ALPHA);
    // Existing shadow lobe composition: authored offsets (-2,+1), (+1,-2)
    // in top-left semantics are negated in the GLES FBO Y coordinate.
    Kernel opacity1={.center=.6f}, opacity2={.center=.4f};
    draw_blur(program,small_v,final,opacity1,0,0,-2,-1,w,h,1,1);
    draw_blur(program,large_v,final,opacity2,0,0,1,2,half_w*2,half_h*2,1,1);
    glBlendFunc(GL_ZERO,GL_ONE_MINUS_SRC_ALPHA);
    draw_blur(program,original,final,identity,0,0,0,0,w,h,1,1);
    glDisable(GL_BLEND);
    save_target(original,out,"shadow-caster.rgba");
    save_target(reduced,out,"shadow-half.rgba");
    save_target(small_v,out,"shadow-small.rgba");
    save_target(large_v,out,"shadow-large.rgba");
    save_target(final,out,"shadow-final.rgba");
    free_target(final);free_target(large_v);free_target(large_h);
    free_target(small_v);free_target(small_h);free_target(reduced);free_target(original);
    glDeleteProgram(program);
}
static void crossfade(const char *out) {
    Target output=target(WIDTH,HEIGHT,NULL);
    bind_target(output);glClearColor(0,0,0,0);glClear(GL_COLOR_BUFFER_BIT);
    GLuint p=program("texture_vertex_shader.glsl","crossfade_fragment_shader.glsl");
    const GLubyte from_data[]={255,0,0,255, 0,128,0,128, 0,0,255,255, 0,0,0,0};
    const GLubyte to_data[]={0,0,0,0, 128,0,128,128, 0,255,255,255, 100,100,0,128};
    glActiveTexture(GL_TEXTURE0);GLuint from=texture(2,2,from_data);
    glActiveTexture(GL_TEXTURE1);GLuint to=texture(2,2,to_data);
    glUseProgram(p);clips(p,0);
    glUniform1i(UNIFORM("uFromTexture"),0);glUniform1i(UNIFORM("uToTexture"),1);
    // union(3,2,14,10, 11,6,15,12)=(3,2,23,16); same original layer map.
    glUniform4f(UNIFORM("uFromTransform"),23.f/14,16.f/10,0,0);
    glUniform4f(UNIFORM("uToTransform"),23.f/15,16.f/12,-8.f/15,-4.f/12);
    glUniform4f(UNIFORM("uFromBounds"),0,0,1,1);
    glUniform4f(UNIFORM("uToBounds"),0,0,1,1);
    glUniform4f(UNIFORM("uFlags"),0,1,0,1);
    glUniform1f(UNIFORM("uBlend"),.4f);glUniform1f(UNIFORM("uAlpha"),.75f);
    glDisable(GL_BLEND);quad(3,2,23,16,1);
    save_target(output,out,"crossfade-copy.rgba");
    glClearColor(16.f/255,32.f/255,64.f/255,1);glClear(GL_COLOR_BUFFER_BIT);
    glEnable(GL_BLEND);glBlendFunc(GL_ONE,GL_ONE_MINUS_SRC_ALPHA);
    quad(3,2,23,16,1);glDisable(GL_BLEND);
    save_target(output,out,"crossfade-over.rgba");
    glActiveTexture(GL_TEXTURE1);glBindTexture(GL_TEXTURE_2D,0);
    glActiveTexture(GL_TEXTURE0);glBindTexture(GL_TEXTURE_2D,0);
    glDeleteTextures(1,&to);glDeleteTextures(1,&from);glDeleteProgram(p);free_target(output);
}
static void backdrop_clip(GLuint p) {
    clips(p,0);
    const GLfloat bounds[]={4,3,20,14},radius[]={4,4};
    glUniform1i(UNIFORM("uClipCount"),1);
    glUniform4fv(UNIFORM("uClips[0]"),1,bounds);
    glUniform2fv(UNIFORM("uClipRadii[0]"),1,radius);
}
static void clear_effect(Target output) {
    bind_target(output);glDisable(GL_BLEND);glClearColor(0,0,0,0);glClear(GL_COLOR_BUFFER_BIT);
}
static void backdrop_effects(const char *out) {
    const int bw=19,bh=13;
    GLubyte backdrop[19*13*4];
    // Deliberately asymmetric actual backdrop, stored bottom-up like GLES FBO.
    // Every row/column differs; a Y flip or sampling past a crop is observable.
    for(int y=0;y<bh;y++)for(int x=0;x<bw;x++){
        size_t i=((size_t)(bh-1-y)*bw+x)*4;
        backdrop[i]=(GLubyte)(10+10*x);
        backdrop[i+1]=(GLubyte)(15+15*y);
        backdrop[i+2]=(GLubyte)(((x*7+y*19)%160)+40);
        backdrop[i+3]=255;
    }
    Target output=target(WIDTH,HEIGHT,NULL);
    glActiveTexture(GL_TEXTURE0);GLuint captured=texture(bw,bh,backdrop);
    // Shape is uploaded image-native v0 row0 (top), unlike the captured FBO.
    GLubyte shape_pixels[4*3*4]={0};
    const GLubyte alpha[]={0,64,128,255, 32,255,255,192, 0,128,255,64};
    for(size_t i=0;i<sizeof(alpha);i++)shape_pixels[4*i+3]=alpha[i];
    glActiveTexture(GL_TEXTURE1);GLuint shape=texture(4,3,shape_pixels);
    GLuint p=program("texture_vertex_shader.glsl","blur_mask_fragment_shader.glsl");
    glUseProgram(p);backdrop_clip(p);
    glUniform1i(UNIFORM("uTexture"),0);glUniform1i(UNIFORM("uShape"),1);
    glUniform4f(UNIFORM("uSampleRect"),.1f,.15f,.75f,.7f);
    glUniform2f(UNIFORM("uSize"),20,14);
    glUniform1f(UNIFORM("uRadius"),4);
    glUniform1f(UNIFORM("uOpacity"),.8f);
    // Asymmetric source crop: top-left texels y=2..9 inclusive and x=1..17.
    // GLES clamp numerical Y is inverted, Vulkan top-left Y is 2.5/13..9.5/13.
    glUniform4f(UNIFORM("uClamp"),1.5f/bw,3.5f/bh,17.5f/bw,10.5f/bh);
    glUniform4f(UNIFORM("uFillTint"),.05f,.1f,.15f,.2f);
    glUniform1f(UNIFORM("uFillMode"),2); // actual source multiply mode
    glUniform4f(UNIFORM("uFillColor"),.8f,.3f,.5f,.25f);
    glUniform1i(UNIFORM("uAuraCount"),0);
    glUniform1f(UNIFORM("uAuraSpread"),0);
    glUniform1f(UNIFORM("uHasShape"),0);
    clear_effect(output);quad(4,3,20,14,1);
    save_target(output,out,"backdrop-rounded-mask.rgba");
    glUniform1f(UNIFORM("uHasShape"),1);
    clear_effect(output);quad(4,3,20,14,1);
    save_target(output,out,"backdrop-shape-mask.rgba");
    const GLfloat aura_rects[]={2,2,6,7,11,5,6,5}, aura_params[]={2,.9f,1,.55f};
    glUniform1f(UNIFORM("uHasShape"),0);
    glUniform1i(UNIFORM("uAuraCount"),2);
    glUniform1f(UNIFORM("uAuraSpread"),3);
    glUniform4fv(UNIFORM("uAuraRects[0]"),2,aura_rects);
    glUniform2fv(UNIFORM("uAuraParams[0]"),2,aura_params);
    glUniform1f(UNIFORM("uFillMode"),0);
    clear_effect(output);quad(4,3,20,14,1);
    save_target(output,out,"backdrop-aura-mask.rgba");
    glDeleteProgram(p);
    p=program("texture_vertex_shader.glsl","glass_fragment_shader.glsl");
    glUseProgram(p);backdrop_clip(p);
    glUniform1i(UNIFORM("uTexture"),0);glUniform1i(UNIFORM("uShape"),1);
    glUniform4f(UNIFORM("uSampleRect"),.1f,.15f,.75f,.7f);
    glUniform2f(UNIFORM("uSampleLimit"),.95f,.92f);
    glUniform2f(UNIFORM("uSize"),20,14);
    glUniform2f(UNIFORM("uCoverage"),24,18);
    glUniform2f(UNIFORM("uBackdropSize"),bw,bh);
    glUniform1f(UNIFORM("uRadius"),4);
    glUniform1f(UNIFORM("uBevel"),3);
    glUniform1f(UNIFORM("uDepth"),5);
    glUniform1f(UNIFORM("uEta"),.75f);
    glUniform1f(UNIFORM("uProfile"),2.5f);
    glUniform1f(UNIFORM("uDisplacement"),6);
    glUniform1f(UNIFORM("uChroma"),.1f);
    glUniform3f(UNIFORM("uLight"),0,-.9347836f,.3552178f);
    glUniform3f(UNIFORM("uSpecular"),.2f,12,.15f);
    glUniform2f(UNIFORM("uAmbient"),.15f,2);
    glUniform1f(UNIFORM("uSaturation"),1.15f);
    glUniform2f(UNIFORM("uRim"),.4f,1);
    glUniform1f(UNIFORM("uRimReflects"),1);
    glUniform4f(UNIFORM("uTint"),.8f,.85f,.92f,.25f);
    glUniform1f(UNIFORM("uOpacity"),.85f);
    glUniform4f(UNIFORM("uLens"),0,0,20,14);
    glUniform1f(UNIFORM("uHasShape"),0);
    clear_effect(output);quad(4,3,20,14,1);
    save_target(output,out,"backdrop-glass-reflect.rgba");
    glUniform1f(UNIFORM("uHasShape"),1);
    glUniform1f(UNIFORM("uRimReflects"),0);
    glUniform1f(UNIFORM("uDisplacement"),0);
    clear_effect(output);quad(4,3,20,14,1);
    save_target(output,out,"backdrop-glass-shaped.rgba");
    glDeleteProgram(p);glActiveTexture(GL_TEXTURE1);glBindTexture(GL_TEXTURE_2D,0);
    glActiveTexture(GL_TEXTURE0);glBindTexture(GL_TEXTURE_2D,0);
    glDeleteTextures(1,&captured);glDeleteTextures(1,&shape);free_target(output);
}
#ifdef LAWN_GLES_EFFECTS_EMBEDDED
int lawn_gles_effects_oracle(int argc,char **argv)
#else
int main(int argc,char **argv)
#endif
 {
    if(argc!=4){fprintf(stderr,"usage: %s shader-directory kernel.txt output-directory\n",argv[0]);return 2;}
    directory=argv[1];
    EGLDisplay display=eglGetDisplay(EGL_DEFAULT_DISPLAY);EGLint major,minor;
    if(display==EGL_NO_DISPLAY||!eglInitialize(display,&major,&minor))die("EGL initialize");
    const EGLint ca[]={EGL_SURFACE_TYPE,EGL_PBUFFER_BIT,EGL_RENDERABLE_TYPE,EGL_OPENGL_ES2_BIT,
        EGL_RED_SIZE,8,EGL_GREEN_SIZE,8,EGL_BLUE_SIZE,8,EGL_ALPHA_SIZE,8,EGL_NONE};
    EGLConfig config;EGLint count;
    if(!eglChooseConfig(display,ca,&config,1,&count)||count!=1)die("EGL config");
    const EGLint sa[]={EGL_WIDTH,WIDTH,EGL_HEIGHT,HEIGHT,EGL_NONE},ctx[]={EGL_CONTEXT_CLIENT_VERSION,2,EGL_NONE};
    EGLSurface surface=eglCreatePbufferSurface(display,config,sa);
    if(!eglBindAPI(EGL_OPENGL_ES_API))die("bind API");
    EGLContext context=eglCreateContext(display,config,EGL_NO_CONTEXT,ctx);
    if(surface==EGL_NO_SURFACE||context==EGL_NO_CONTEXT||!eglMakeCurrent(display,surface,surface,context))die("current");
    printf("EGL %d.%d GL %s renderer %s\n",major,minor,glGetString(GL_VERSION),glGetString(GL_RENDERER));
    glDisable(GL_DITHER);
    crossfade(argv[3]);
    shadow(argv[3],argv[2]);
    backdrop_effects(argv[3]);
    eglMakeCurrent(display,EGL_NO_SURFACE,EGL_NO_SURFACE,EGL_NO_CONTEXT);
    eglDestroyContext(display,context);eglDestroySurface(display,surface);eglTerminate(display);
    return 0;
}
