/* SPDX-License-Identifier: MIT. Assisted-by: LLM.
 * GLES 3 counterpart of draw_cost.c. Flush groups are reported separately:
 * GL has no application command-buffer boundary. No software fallback allowed.
 */
#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <GLES3/gl3.h>
#include <time.h>
#include <stdint.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <errno.h>
#define REQUIRE(x) do {if(!(x)){fprintf(stderr,"failed: %s EGL=%x GL=%x\n",#x,eglGetError(),glGetError());exit(1);}}while(0)
static uint64_t ns(clockid_t c) {struct timespec t;if(clock_gettime(c,&t))abort();return (uint64_t)t.tv_sec*1000000000+t.tv_nsec;}
static unsigned number(const char *s,unsigned max) {char *e;errno=0;unsigned long n=strtoul(s,&e,10);if(errno||!*s||*e||n<1||n>max)exit(2);return (unsigned)n;}
static GLuint shader(GLenum type,const char *source) {GLuint s=glCreateShader(type);glShaderSource(s,1,&source,NULL);glCompileShader(s);GLint ok;glGetShaderiv(s,GL_COMPILE_STATUS,&ok);if(!ok){char log[4096];glGetShaderInfoLog(s,sizeof(log),NULL,log);fprintf(stderr,"%s\n",log);exit(1);}return s;}
int main(int argc,char **argv) {
    if(argc!=6){fprintf(stderr,"usage: %s variant draws frames flush_groups pipeline_period\n",argv[0]);return 2;}
    const char *names[]={"same","push","descriptor","vertex","pipeline","dynamic","indexed"};unsigned v=0;while(v<7&&strcmp(argv[1],names[v]))v++;if(v==7)return 2;
    unsigned draws=number(argv[2],100000),frames=number(argv[3],10000),groups=number(argv[4],256),period=number(argv[5],100000);if(groups>draws)return 2;
    PFNEGLGETPLATFORMDISPLAYEXTPROC get_display=(PFNEGLGETPLATFORMDISPLAYEXTPROC)eglGetProcAddress("eglGetPlatformDisplayEXT");REQUIRE(get_display);
    EGLDisplay display=get_display(EGL_PLATFORM_SURFACELESS_MESA,EGL_DEFAULT_DISPLAY,NULL);REQUIRE(display!=EGL_NO_DISPLAY);REQUIRE(eglInitialize(display,NULL,NULL));REQUIRE(eglBindAPI(EGL_OPENGL_ES_API));
    EGLint attrs[]={EGL_SURFACE_TYPE,EGL_PBUFFER_BIT,EGL_RENDERABLE_TYPE,EGL_OPENGL_ES3_BIT,EGL_RED_SIZE,8,EGL_GREEN_SIZE,8,EGL_BLUE_SIZE,8,EGL_ALPHA_SIZE,8,EGL_NONE};
    EGLConfig config;EGLint n;REQUIRE(eglChooseConfig(display,attrs,&config,1,&n)&&n==1);
    EGLint pbuffer_attrs[]={EGL_WIDTH,64,EGL_HEIGHT,64,EGL_NONE};EGLSurface surface=eglCreatePbufferSurface(display,config,pbuffer_attrs);REQUIRE(surface!=EGL_NO_SURFACE);
    EGLint context_attrs[]={EGL_CONTEXT_CLIENT_VERSION,3,EGL_NONE};EGLContext context=eglCreateContext(display,config,EGL_NO_CONTEXT,context_attrs);REQUIRE(context!=EGL_NO_CONTEXT);REQUIRE(eglMakeCurrent(display,surface,surface,context));
    const char *renderer=(const char*)glGetString(GL_RENDERER);fprintf(stderr,"DRAW_COST_GL_RENDERER=%s\n",renderer);fprintf(stderr,"DRAW_COST_GL_VERSION=%s\n",glGetString(GL_VERSION));REQUIRE(renderer&&strstr(renderer,"zink"));
    GLuint vs=shader(GL_VERTEX_SHADER,"#version 300 es\nlayout(location=0) in vec2 position;layout(std140) uniform Color{vec4 color;};uniform float scale;out vec4 shade;void main(){gl_Position=vec4(position*scale,0,1);shade=color;}");
    GLuint fs=shader(GL_FRAGMENT_SHADER,"#version 300 es\nprecision highp float;in vec4 shade;out vec4 color;void main(){color=shade;}");
    GLuint programs[2];GLint scale_location[2];for(unsigned i=0;i<2;i++){programs[i]=glCreateProgram();glAttachShader(programs[i],vs);glAttachShader(programs[i],fs);glLinkProgram(programs[i]);GLint ok;glGetProgramiv(programs[i],GL_LINK_STATUS,&ok);REQUIRE(ok);glUseProgram(programs[i]);scale_location[i]=glGetUniformLocation(programs[i],"scale");REQUIRE(scale_location[i]>=0);glUniform1f(scale_location[i],1);GLuint block=glGetUniformBlockIndex(programs[i],"Color");REQUIRE(block!=GL_INVALID_INDEX);glUniformBlockBinding(programs[i],block,0);}
    GLuint vao;glGenVertexArrays(1,&vao);glBindVertexArray(vao);GLuint buffers[4];glGenBuffers(4,buffers);
    const float vertices[]={-0.125f,-0.125f,0.125f,-0.125f,0,0.125f},color[]={0.25f,0.5f,0.75f,1};const uint32_t indices[]={0,1,2};
    unsigned char vertex_data[128]={0};memcpy(vertex_data,vertices,sizeof(vertices));memcpy(vertex_data+64,vertices,sizeof(vertices));
    glBindBuffer(GL_ARRAY_BUFFER,buffers[0]);glBufferData(GL_ARRAY_BUFFER,sizeof(vertex_data),vertex_data,GL_STATIC_DRAW);glVertexAttribPointer(0,2,GL_FLOAT,GL_FALSE,8,0);glEnableVertexAttribArray(0);
    glBindBuffer(GL_ELEMENT_ARRAY_BUFFER,buffers[1]);glBufferData(GL_ELEMENT_ARRAY_BUFFER,sizeof(indices),indices,GL_STATIC_DRAW);
    for(unsigned i=2;i<4;i++){glBindBuffer(GL_UNIFORM_BUFFER,buffers[i]);glBufferData(GL_UNIFORM_BUFFER,sizeof(color),color,GL_STATIC_DRAW);}glBindBufferBase(GL_UNIFORM_BUFFER,0,buffers[2]);
    glViewport(0,0,64,64);glEnable(GL_SCISSOR_TEST);glClearColor(0,0,0,1);glFinish();REQUIRE(glGetError()==GL_NO_ERROR);
    uint64_t record=0,cpu=0,total=0;for(unsigned frame=0;frame<frames+3;frame++){
        uint64_t start=ns(CLOCK_MONOTONIC),cpu_start=ns(CLOCK_THREAD_CPUTIME_ID);
        for(unsigned group=0;group<groups;group++) {
            glUseProgram(programs[0]);glUniform1f(scale_location[0],1);glBindBufferBase(GL_UNIFORM_BUFFER,0,buffers[2]);glBindBuffer(GL_ARRAY_BUFFER,buffers[0]);glVertexAttribPointer(0,2,GL_FLOAT,GL_FALSE,8,0);glScissor(0,0,64,64);glClear(GL_COLOR_BUFFER_BIT);
            unsigned first=(unsigned)((uint64_t)draws*group/groups),end=(unsigned)((uint64_t)draws*(group+1)/groups);
            for(unsigned i=first;i<end;i++){
                if(v==1)glUniform1f(scale_location[0],(i&1)?1:0.99f);
                if(v==2)glBindBufferBase(GL_UNIFORM_BUFFER,0,buffers[2+(i&1)]);
                if(v==3)glVertexAttribPointer(0,2,GL_FLOAT,GL_FALSE,8,(void*)(uintptr_t)((i&1)*64));
                if(v==4&&i%period==0) {
                    glUseProgram(programs[(i/period)&1]);
                    if((i/period)&1)glEnable(GL_BLEND);else glDisable(GL_BLEND);
                    glBlendFunc(GL_ONE,GL_ZERO);
                }
                if(v==5)glScissor(0,0,64-(i&1),64);
                if(v==6)glDrawElements(GL_TRIANGLES,3,GL_UNSIGNED_INT,0);else glDrawArrays(GL_TRIANGLES,0,3);
            }
            if(groups>1)glFlush();
        }
        uint64_t cpu_end=ns(CLOCK_THREAD_CPUTIME_ID),record_end=ns(CLOCK_MONOTONIC);glFinish();uint64_t end=ns(CLOCK_MONOTONIC);REQUIRE(glGetError()==GL_NO_ERROR);
        if(frame>=3){record+=record_end-start;cpu+=cpu_end-cpu_start;total+=end-start;}
    }
    unsigned char pixel[4],expected[]={64,128,191,255};glReadPixels(32,32,1,1,GL_RGBA,GL_UNSIGNED_BYTE,pixel);REQUIRE(glGetError()==GL_NO_ERROR);bool good=true;for(unsigned i=0;i<4;i++)if(abs((int)pixel[i]-expected[i])>1)good=false;double n_draws=(double)draws*frames;
    printf("{\"variant\":\"%s\",\"draws\":%u,\"frames\":%u,\"flush_groups\":%u,\"pipeline_period\":%u,\"record_ns_per_draw\":%.3f,\"cpu_ns_per_draw\":%.3f,\"drained_ns_per_draw\":%.3f,\"draws_per_second\":%.3f,\"pixel\":[%u,%u,%u,%u],\"output_verified\":%s}\n",names[v],draws,frames,groups,period,record/n_draws,cpu/n_draws,total/n_draws,1e9*n_draws/total,pixel[0],pixel[1],pixel[2],pixel[3],good?"true":"false");
    glDeleteProgram(programs[0]);glDeleteProgram(programs[1]);glDeleteShader(vs);glDeleteShader(fs);glDeleteBuffers(4,buffers);glDeleteVertexArrays(1,&vao);eglMakeCurrent(display,EGL_NO_SURFACE,EGL_NO_SURFACE,EGL_NO_CONTEXT);eglDestroyContext(display,context);eglDestroySurface(display,surface);eglTerminate(display);return good?0:1;
}
