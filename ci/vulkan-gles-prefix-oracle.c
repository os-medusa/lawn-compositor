// SPDX-License-Identifier: BSD-3-Clause
// Real root attachment prefix capture, source blur, lens and continuation.
#include <GLES3/gl3.h>
#include <math.h>
#define LAWN_GLES_EFFECTS_EMBEDDED
#include "vulkan-gles-effects-oracle.c"
#undef LAWN_GLES_EFFECTS_EMBEDDED

static void crop_clamp(GLuint p, int rw, int rh, int aw, int ah) {
    glUniform4f(UNIFORM("uClamp"), .5f/aw, (ah-rh+.5f)/ah,
              (rw-.5f)/aw, (ah-.5f)/ah);
}
static void filter_prefix(GLuint p,Target input,Target output,Kernel k,
                           int rw,int rh,int horizontal) {
    bind_target(output);glDisable(GL_BLEND);
    glClearColor(0,0,0,0);glClear(GL_COLOR_BUFFER_BIT);
    kernel_uniforms(p,k,horizontal?1.f/input.w:0.f,horizontal?0.f:1.f/input.h);
    crop_clamp(p,rw,rh,input.w,input.h);
    glActiveTexture(GL_TEXTURE0);glBindTexture(GL_TEXTURE_2D,input.texture);
    // Source BackdropFilter draws its valid texels at TOP of allocation.
    // shadow_quad's UV starts v0 bottom, but source valid crop is at top;
    // use exact original inverted draw_quad sampling instead.
    GLfloat xy[]={-1.f,1.f,2.f*rw/output.w-1.f,1.f,
                  -1.f,1.f-2.f*rh/output.h,2.f*rw/output.w-1.f,1.f-2.f*rh/output.h};
    GLfloat uv[]={0,1,(float)rw/input.w,1,0,1.f-(float)rh/input.h,
                  (float)rw/input.w,1.f-(float)rh/input.h};
    glEnableVertexAttribArray(0);glEnableVertexAttribArray(1);
    glVertexAttribPointer(0,2,GL_FLOAT,GL_FALSE,0,xy);
    glVertexAttribPointer(1,2,GL_FLOAT,GL_FALSE,0,uv);
    glDrawArrays(GL_TRIANGLE_STRIP,0,4);
    glDisableVertexAttribArray(0);glDisableVertexAttribArray(1);
    glBindTexture(GL_TEXTURE_2D,0);
    if(glGetError()!=GL_NO_ERROR)die("filter prefix");
}
static void prefix(const char *out,Kernel hx,Kernel vy,int glass) {
    // Source geometry: lens(5,4,22,16), clip and coverage(0,0,32,24).
    // Plain sigma3 support9, quality .33 -> reduced11x8, scratch alloc64x64.
    // Glass defaults sigma1.2/support90/quality1 -> 32x24 exact allocation.
    int rw=glass?32:11,rh=glass?24:8,aw=glass?32:64,ah=glass?24:64;
    Target root=target(WIDTH,HEIGHT,NULL),capture=target(aw,ah,NULL),
           h=target(aw,ah,NULL),v=target(aw,ah,NULL);
    GLuint solid=program("color_vertex_shader.glsl","color_fragment_shader.glsl");
    GLuint blur=plain_program("blur_fragment_shader.glsl");
    GLuint p=program("texture_vertex_shader.glsl",glass?"glass_fragment_shader.glsl":"blur_mask_fragment_shader.glsl");
    bind_target(root);glClearColor(16.f/255,32.f/255,64.f/255,1);glClear(GL_COLOR_BUFFER_BIT);
    fill(solid,0,0,13,12,1,0,0,1,0);
    fill(solid,10,8,12,10,0,1,0,.5f,0);
    fill(solid,20,0,12,8,0,0,1,1,0);
    save_target(root,out,glass?"prefix-glass-source.rgba":"prefix-plain-source.rgba");
    bind_target(capture);glClearColor(0,0,0,0);glClear(GL_COLOR_BUFFER_BIT);
    glBindFramebuffer(GL_READ_FRAMEBUFFER,root.fbo);glBindFramebuffer(GL_DRAW_FRAMEBUFFER,capture.fbo);
    glBlitFramebuffer(0,0,32,24,0,ah-rh,rw,ah,GL_COLOR_BUFFER_BIT,glass?GL_NEAREST:GL_LINEAR);
    glBindFramebuffer(GL_FRAMEBUFFER,capture.fbo);
    if(glGetError()!=GL_NO_ERROR)die("source prefix blit");
    save_target(capture,out,glass?"prefix-glass-capture.rgba":"prefix-plain-capture.rgba");
    filter_prefix(blur,capture,h,hx,rw,rh,1);
    filter_prefix(blur,h,v,vy,rw,rh,0);
    save_target(v,out,glass?"prefix-glass-blurred.rgba":"prefix-plain-blurred.rgba");
    bind_target(root);glUseProgram(p);clips(p,0);
    glActiveTexture(GL_TEXTURE0);glBindTexture(GL_TEXTURE_2D,v.texture);
    glUniform1i(UNIFORM("uTexture"),0);glUniform1i(UNIFORM("uShape"),1);
    glUniform4f(UNIFORM("uSampleRect"),(5.f/32)*rw/aw,(4.f/24)*rh/ah,(22.f/32)*rw/aw,(16.f/24)*rh/ah);
    glUniform2f(UNIFORM("uSize"),22,16);glUniform1f(UNIFORM("uRadius"),4);
    glUniform1f(UNIFORM("uOpacity"),.8f);glUniform1f(UNIFORM("uHasShape"),0);
    crop_clamp(p,rw,rh,aw,ah);
    if(glass) {
        // Exact default material mapping apply_glass_material + source rounded clip.
        GLfloat bounds[]={5,4,22,16},radius[]={4,4};
        glUniform1i(UNIFORM("uClipCount"),1);
        glUniform4fv(UNIFORM("uClips[0]"),1,bounds);
        glUniform2fv(UNIFORM("uClipRadii[0]"),1,radius);
        glUniform2f(UNIFORM("uCoverage"),32,24);glUniform2f(UNIFORM("uBackdropSize"),rw,rh);
        glUniform2f(UNIFORM("uSampleLimit"),(float)rw/aw,(float)rh/ah);
        glUniform1f(UNIFORM("uBevel"),14);glUniform1f(UNIFORM("uDepth"),16);
        glUniform1f(UNIFORM("uEta"),1.f/1.7f);glUniform1f(UNIFORM("uProfile"),2.5f);
        glUniform1f(UNIFORM("uDisplacement"),36);glUniform1f(UNIFORM("uChroma"),.05f);
        float angle=(float)(50.*3.14159265358979323846/180.);
        float lx=cosf(angle),ly=sinf(angle),len=sqrtf(lx*lx+ly*ly+.38f*.38f);
        glUniform3f(UNIFORM("uLight"),lx/len,ly/len,.38f/len);
        glUniform3f(UNIFORM("uSpecular"),0,42,0);glUniform2f(UNIFORM("uAmbient"),0,4);
        glUniform1f(UNIFORM("uSaturation"),1);glUniform2f(UNIFORM("uRim"),0,1);
        glUniform1f(UNIFORM("uRimReflects"),0);glUniform4f(UNIFORM("uTint"),1,1,1,.12f);
        glUniform4f(UNIFORM("uLens"),0,0,22,16);
    } else {
        glUniform1i(UNIFORM("uAuraCount"),0);glUniform1f(UNIFORM("uAuraSpread"),0);
        glUniform4f(UNIFORM("uFillTint"),.08f,.04f,.02f,.10f);
        glUniform1f(UNIFORM("uFillMode"),0);glUniform4f(UNIFORM("uFillColor"),0,0,0,0);
    }
    glEnable(GL_BLEND);glBlendFunc(GL_ONE,GL_ONE_MINUS_SRC_ALPHA);
    quad(5,4,22,16,1);glDisable(GL_BLEND);
    save_target(root,out,glass?"prefix-glass-before-foreground.rgba":"prefix-plain-before-foreground.rgba");
    fill(solid,12,10,3,3,1,0,1,1,0);
    save_target(root,out,glass?"prefix-glass-final.rgba":"prefix-plain-final.rgba");
    glBindTexture(GL_TEXTURE_2D,0);glDeleteProgram(p);glDeleteProgram(blur);glDeleteProgram(solid);
    free_target(v);free_target(h);free_target(capture);free_target(root);
}
#ifdef LAWN_GLES_PREFIX_EMBEDDED
int lawn_gles_prefix_oracle(int argc,char **argv)
#else
int main(int argc,char **argv)
#endif
 {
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
    Kernel x={0},y={0},g={0};read_kernel(file,&x);read_kernel(file,&y);read_kernel(file,&g);fclose(file);
    prefix(argv[3],x,y,0);prefix(argv[3],g,g,1);
    eglMakeCurrent(display,EGL_NO_SURFACE,EGL_NO_SURFACE,EGL_NO_CONTEXT);
    eglDestroyContext(display,context);eglDestroySurface(display,surface);eglTerminate(display);
    return 0;
}
