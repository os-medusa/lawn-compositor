// SPDX-License-Identifier: BSD-3-Clause
// Source grid row-major vertices and exact cell indices, real source GLES.
#define main primitive_oracle_main
#include "vulkan-gles-oracle.c"
#undef main
static const GLubyte pix[]={
  255,0,0,255, 0,128,0,128, 0,0,255,255, 255,255,0,255,
  0,64,64,128, 160,80,0,200, 0,0,0,0, 30,80,160,200,
  160,0,160,160, 10,30,80,100, 0,180,120,200, 255,255,255,255
};
static void grid(GLuint p,GLuint texture,int cols,int rows,const double *points,
                 int clipped,const double *clip,float radius,float alpha,int turned) {
    size_t count=(size_t)(cols+1)*(rows+1), nc=(size_t)cols*rows*6;
    GLfloat *vertices=malloc(count*2*sizeof(*vertices)),*uv=malloc(count*2*sizeof(*uv));
    GLushort *indices=malloc(nc*sizeof(*indices));if(!vertices||!uv||!indices)die("grid allocation");
    for(int r=0;r<=rows;r++)for(int c=0;c<=cols;c++){
        size_t i=(size_t)r*(cols+1)+c;
        double x=points[2*i]/32.,y=points[2*i+1]/24.;
        // Original quad_for transform1 uses output viewport24x32.
        double u=turned?y:x,v=turned?1.-x:y;
        vertices[2*i]=(float)(2*u-1);vertices[2*i+1]=(float)(1-2*v);
        uv[2*i]=(float)((double)c/cols);uv[2*i+1]=(float)((double)r/rows);
    }
    size_t i=0;
    for(int r=0;r<rows;r++)for(int c=0;c<cols;c++){
        GLushort a=(GLushort)(r*(cols+1)+c),b=(GLushort)(a+1),d=(GLushort)(a+cols+1),e=(GLushort)(d+1);
        indices[i++]=a;indices[i++]=b;indices[i++]=d;indices[i++]=d;indices[i++]=b;indices[i++]=e;
    }
    glUseProgram(p);clips(p,0);
    glUniform4f(UNIFORM("uViewportRect"),0,0,turned?24:32,turned?32:24);
    glUniform1i(UNIFORM("uOutputTransform"),turned);
    if(clipped){
        GLfloat bound[]={(float)clip[0],(float)clip[1],(float)clip[2],(float)clip[3]},r[]={radius,radius};
        glUniform1i(UNIFORM("uClipCount"),1);
        glUniform4fv(UNIFORM("uClips[0]"),1,bound);glUniform2fv(UNIFORM("uClipRadii[0]"),1,r);
    }
    glActiveTexture(GL_TEXTURE0);glBindTexture(GL_TEXTURE_2D,texture);
    glUniform1i(UNIFORM("uTexture"),0);glUniform1f(UNIFORM("uAlpha"),alpha);
    glUniform1f(UNIFORM("uSwizzle"),0);glUniform1f(UNIFORM("uHasAlpha"),1);
    glEnable(GL_BLEND);glBlendFunc(GL_ONE,GL_ONE_MINUS_SRC_ALPHA);
    glEnableVertexAttribArray(0);glEnableVertexAttribArray(1);
    glVertexAttribPointer(0,2,GL_FLOAT,GL_FALSE,0,vertices);glVertexAttribPointer(1,2,GL_FLOAT,GL_FALSE,0,uv);
    glDrawElements(GL_TRIANGLES,(GLsizei)nc,GL_UNSIGNED_SHORT,indices);
    glDisableVertexAttribArray(0);glDisableVertexAttribArray(1);glDisable(GL_BLEND);
    glBindTexture(GL_TEXTURE_2D,0);
    free(vertices);free(uv);free(indices);
    if(glGetError()!=GL_NO_ERROR)die("source grid draw");
}
static void save(const char *out,const char *name,int w,int h){
    unsigned char *data=malloc((size_t)w*h*4);if(!data)die("grid read");
    glReadPixels(0,0,w,h,GL_RGBA,GL_UNSIGNED_BYTE,data);if(glGetError()!=GL_NO_ERROR)die("grid readback");
    char path[4096];int n=snprintf(path,sizeof(path),"%s/%s",out,name);
    if(n<0||(size_t)n>=sizeof(path))die("file path");
    FILE *f=fopen(path,"wb");if(!f)die("file");
    for(int y=h-1;y>=0;y--)if(fwrite(data+(size_t)y*w*4,1,(size_t)w*4,f)!=(size_t)w*4)die("grid output");
    if(fclose(f))die("grid output close");
    free(data);
}
int main(int argc,char **argv){
    if(argc!=4){fprintf(stderr,"usage: %s shader-dir genie.txt output-dir\n",argv[0]);return 2;}
    directory=argv[1];EGLDisplay display=eglGetDisplay(EGL_DEFAULT_DISPLAY);EGLint major,minor;
    if(display==EGL_NO_DISPLAY||!eglInitialize(display,&major,&minor))die("EGL initialize");
    const EGLint ca[]={EGL_SURFACE_TYPE,EGL_PBUFFER_BIT,EGL_RENDERABLE_TYPE,EGL_OPENGL_ES2_BIT,
      EGL_RED_SIZE,8,EGL_GREEN_SIZE,8,EGL_BLUE_SIZE,8,EGL_ALPHA_SIZE,8,EGL_NONE};
    EGLConfig config;EGLint count;if(!eglChooseConfig(display,ca,&config,1,&count)||count!=1)die("EGL config");
    const EGLint sa[]={EGL_WIDTH,32,EGL_HEIGHT,32,EGL_NONE},ctx[]={EGL_CONTEXT_CLIENT_VERSION,2,EGL_NONE};
    EGLSurface surface=eglCreatePbufferSurface(display,config,sa);
    if(!eglBindAPI(EGL_OPENGL_ES_API))die("bind API");
    EGLContext context=eglCreateContext(display,config,EGL_NO_CONTEXT,ctx);
    if(surface==EGL_NO_SURFACE||context==EGL_NO_CONTEXT||!eglMakeCurrent(display,surface,surface,context))die("current");
    printf("EGL %d.%d GL %s renderer %s\n",major,minor,glGetString(GL_VERSION),glGetString(GL_RENDERER));
    glDisable(GL_DITHER);
    GLuint p=program("texture_vertex_shader.glsl","texture_fragment_shader.glsl");
    GLuint t;glGenTextures(1,&t);glBindTexture(GL_TEXTURE_2D,t);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MIN_FILTER,GL_LINEAR);glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MAG_FILTER,GL_LINEAR);
    glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_S,GL_CLAMP_TO_EDGE);glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_T,GL_CLAMP_TO_EDGE);
    glTexImage2D(GL_TEXTURE_2D,0,GL_RGBA,4,3,0,GL_RGBA,GL_UNSIGNED_BYTE,pix);
    const double points[]={2,2.5,10,2.5,18,3.25,28,2.5,3.5,9.5,12,9.5,19.5,10.25,26,8.5,8,18.5,14,18.5,20,17.25,23,20};
    const double clip[]={2,2,27,20};
    for(int turned=0;turned<=1;turned++){
      glViewport(0,0,turned?24:32,turned?32:24);
      glClearColor(16.f/255,32.f/255,64.f/255,1);glClear(GL_COLOR_BUFFER_BIT);
      grid(p,t,3,2,points,1,clip,3,.7f,turned);
      save(argv[3],turned?"grid-rotated.rgba":"grid-deformed.rgba",turned?24:32,turned?32:24);
    }
    FILE *f=fopen(argv[2],"r");if(!f)die("genie source");
    int cols,rows,has_clip;double genie_clip[4];
    if(fscanf(f,"%d %d %d %lf %lf %lf %lf",&cols,&rows,&has_clip,&genie_clip[0],&genie_clip[1],&genie_clip[2],&genie_clip[3])!=7)die("genie header");
    size_t n=(size_t)(cols+1)*(rows+1)*2;double *coords=malloc(n*sizeof(*coords));if(!coords)die("genie points");
    for(size_t i=0;i<n;i++)if(fscanf(f,"%lf",&coords[i])!=1)die("genie point");
    fclose(f);glViewport(0,0,32,24);glClearColor(16.f/255,32.f/255,64.f/255,1);glClear(GL_COLOR_BUFFER_BIT);
    grid(p,t,cols,rows,coords,has_clip,genie_clip,0,.7f,0);save(argv[3],"grid-genie.rgba",32,24);
    free(coords);glDeleteProgram(p);glDeleteTextures(1,&t);
    eglMakeCurrent(display,EGL_NO_SURFACE,EGL_NO_SURFACE,EGL_NO_CONTEXT);
    eglDestroyContext(display,context);eglDestroySurface(display,surface);eglTerminate(display);
    return 0;
}
