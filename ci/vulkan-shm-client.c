// SPDX-License-Identifier: BSD-3-Clause
/* A real, deterministic, disposable Wayland XDG/SHM client for CI.
 * No real display is used: the parent supplies an isolated named socket. */
#define _GNU_SOURCE
#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/types.h>
#include <unistd.h>
#include <wayland-client.h>
#include "xdg-shell-client-protocol.h"
#include "wlr-layer-shell-unstable-v1-client-protocol.h"
#define WIDTH 64
#define HEIGHT 48
#define REQUIRE(x) do { if (!(x)) { fprintf(stderr, "SHM client failed: %s (errno=%d)\n", #x, errno); exit(1); } } while (0)
struct state {
    struct wl_compositor *compositor;
    struct wl_shm *shm;
    struct xdg_wm_base *wm;
    struct wl_surface *surface;
    struct xdg_surface *xdg;
    struct xdg_toplevel *toplevel;
    struct zwlr_layer_shell_v1 *layer_shell;
    struct zwlr_layer_surface_v1 *layer;
    struct wl_output *output;
    struct wl_buffer *buffer;
    int use_layer, configured, committed, done, closed;
    uint32_t frame_time;
};
static void wm_ping(void *data, struct xdg_wm_base *wm, uint32_t serial) {
    (void)data; xdg_wm_base_pong(wm, serial);
}
static const struct xdg_wm_base_listener wm_listener = {.ping=wm_ping};
static void output_geometry(void *data,struct wl_output *out,int32_t x,int32_t y,int32_t pw,int32_t ph,int32_t subpixel,const char *make,const char *model,int32_t transform) {
    (void)data;(void)out;(void)x;(void)y;(void)pw;(void)ph;(void)subpixel;(void)make;(void)model;(void)transform;
}
static void output_mode(void *data,struct wl_output *out,uint32_t flags,int32_t w,int32_t h,int32_t refresh) {
    (void)data;(void)out;(void)flags;(void)w;(void)h;(void)refresh;
}
static const struct wl_output_listener output_listener={.geometry=output_geometry,.mode=output_mode};
static void global(void *data, struct wl_registry *registry, uint32_t name,
                   const char *interface, uint32_t version) {
    struct state *s=data;
    if (!strcmp(interface,"wl_compositor")) {
        REQUIRE(version>=4);
        s->compositor=wl_registry_bind(registry,name,&wl_compositor_interface,4);
    } else if (!strcmp(interface,"wl_shm")) {
        s->shm=wl_registry_bind(registry,name,&wl_shm_interface,1);
    } else if (!strcmp(interface,"xdg_wm_base")) {
        s->wm=wl_registry_bind(registry,name,&xdg_wm_base_interface,1);
        REQUIRE(s->wm);
        REQUIRE(xdg_wm_base_add_listener(s->wm,&wm_listener,s)==0);
    } else if (!strcmp(interface,"zwlr_layer_shell_v1") && s->use_layer) {
        s->layer_shell=wl_registry_bind(registry,name,&zwlr_layer_shell_v1_interface,1);
    } else if (!strcmp(interface,"wl_output") && !s->output) {
        s->output=wl_registry_bind(registry,name,&wl_output_interface,1);
        REQUIRE(s->output); REQUIRE(wl_output_add_listener(s->output,&output_listener,s)==0);
    }
}
static void global_remove(void *data, struct wl_registry *r, uint32_t name) {
    (void)data;(void)r;(void)name;
}
static const struct wl_registry_listener registry_listener={.global=global,.global_remove=global_remove};
static void frame_done(void *data, struct wl_callback *cb, uint32_t time) {
    struct state *s=data;
    REQUIRE(s->configured && s->committed);
    s->done=1;s->frame_time=time;
    wl_callback_destroy(cb);
}
static const struct wl_callback_listener frame_listener={.done=frame_done};
static void attach_buffer(struct state *s) {
    if (s->committed) return;
    const size_t size=WIDTH*HEIGHT*4;
    int fd=memfd_create("lawn-vulkan-ci-shm",MFD_CLOEXEC);
    REQUIRE(fd>=0); REQUIRE(ftruncate(fd,(off_t)size)==0);
    uint32_t *pixels=mmap(NULL,size,PROT_READ|PROT_WRITE,MAP_SHARED,fd,0);
    REQUIRE(pixels!=MAP_FAILED);
    for (unsigned y=0;y<HEIGHT;++y) for(unsigned x=0;x<WIDTH;++x)
        pixels[y*WIDTH+x]=((x<WIDTH/2)^(y<HEIGHT/2))?0xff1f75ce:0xffff5030;
    struct wl_shm_pool *pool=wl_shm_create_pool(s->shm,fd,(int32_t)size);
    REQUIRE(pool); REQUIRE(close(fd)==0);
    s->buffer=wl_shm_pool_create_buffer(pool,0,WIDTH,HEIGHT,WIDTH*4,WL_SHM_FORMAT_XRGB8888);
    REQUIRE(s->buffer); wl_shm_pool_destroy(pool);
    REQUIRE(munmap(pixels,size)==0);
    struct wl_callback *callback=wl_surface_frame(s->surface);
    REQUIRE(callback);REQUIRE(wl_callback_add_listener(callback,&frame_listener,s)==0);
    wl_surface_attach(s->surface,s->buffer,0,0);
    wl_surface_damage_buffer(s->surface,0,0,WIDTH,HEIGHT);
    wl_surface_commit(s->surface);
    s->committed=1;
}
static void configure(void *data,struct xdg_surface *surface,uint32_t serial) {
    struct state *s=data; xdg_surface_ack_configure(surface,serial);
    s->configured=1; attach_buffer(s);
}
static const struct xdg_surface_listener surface_listener={.configure=configure};
static void layer_configure(void *data,struct zwlr_layer_surface_v1 *layer,uint32_t serial,uint32_t w,uint32_t h) {
    struct state *s=data; REQUIRE(w==WIDTH && h==HEIGHT);
    zwlr_layer_surface_v1_ack_configure(layer,serial);
    s->configured=1; attach_buffer(s);
}
static void layer_closed(void *data,struct zwlr_layer_surface_v1 *layer) {
    (void)layer; ((struct state *)data)->closed=1;
}
static const struct zwlr_layer_surface_v1_listener layer_listener={.configure=layer_configure,.closed=layer_closed};
static void top_configure(void *data,struct xdg_toplevel *top,int32_t w,int32_t h,
                          struct wl_array *states) {
    (void)data;(void)top;(void)w;(void)h;(void)states;
}
static void top_close(void *data,struct xdg_toplevel *top) {
    (void)top; ((struct state *)data)->closed=1;
}
static const struct xdg_toplevel_listener top_listener={.configure=top_configure,.close=top_close};
int main(int argc,char **argv) {
    REQUIRE(argc==3 && !strcmp(argv[1],"--role") && (!strcmp(argv[2],"layer")||!strcmp(argv[2],"xdg")));
    struct state s={.use_layer=!strcmp(argv[2],"layer")};
    struct wl_display *display=wl_display_connect(NULL);
    REQUIRE(display);
    struct wl_registry *registry=wl_display_get_registry(display);
    REQUIRE(registry); REQUIRE(wl_registry_add_listener(registry,&registry_listener,&s)==0);
    REQUIRE(wl_display_roundtrip(display)>=0);
    REQUIRE(s.compositor && s.shm && s.output && (s.use_layer ? !!s.layer_shell : !!s.wm));
    s.surface=wl_compositor_create_surface(s.compositor); REQUIRE(s.surface);
    if(s.use_layer) {
        puts("ACTUAL_REGISTRY wl_compositor wl_shm zwlr_layer_shell_v1 wl_output");
        s.layer=zwlr_layer_shell_v1_get_layer_surface(s.layer_shell,s.surface,s.output,ZWLR_LAYER_SHELL_V1_LAYER_TOP,"lawn-vulkan-ci-ordinary-layer");
        REQUIRE(s.layer); REQUIRE(zwlr_layer_surface_v1_add_listener(s.layer,&layer_listener,&s)==0);
        zwlr_layer_surface_v1_set_size(s.layer,WIDTH,HEIGHT);
        zwlr_layer_surface_v1_set_anchor(s.layer,ZWLR_LAYER_SURFACE_V1_ANCHOR_TOP|ZWLR_LAYER_SURFACE_V1_ANCHOR_LEFT);
        zwlr_layer_surface_v1_set_keyboard_interactivity(s.layer,ZWLR_LAYER_SURFACE_V1_KEYBOARD_INTERACTIVITY_NONE);
    } else {
        puts("ACTUAL_REGISTRY wl_compositor wl_shm xdg_wm_base wl_output");
        s.xdg=xdg_wm_base_get_xdg_surface(s.wm,s.surface);REQUIRE(s.xdg);
        REQUIRE(xdg_surface_add_listener(s.xdg,&surface_listener,&s)==0);
        s.toplevel=xdg_surface_get_toplevel(s.xdg); REQUIRE(s.toplevel);
        REQUIRE(xdg_toplevel_add_listener(s.toplevel,&top_listener,&s)==0);
        xdg_toplevel_set_title(s.toplevel,"Synthetic Lawn Vulkan CI SHM");
        xdg_toplevel_set_app_id(s.toplevel,"org.lawn.ci.synthetic-shm");
    }
    wl_surface_commit(s.surface);
    while(!s.done && !s.closed) REQUIRE(wl_display_dispatch(display)>=0);
    REQUIRE(s.configured && s.committed && s.done && !s.closed);
    printf("ACTUAL_SHM_FRAME_PASS role=%s %dx%d frame_time=%u\n",argv[2],WIDTH,HEIGHT,s.frame_time);
    fflush(stdout);
    if(s.buffer)wl_buffer_destroy(s.buffer);
    if(s.layer)zwlr_layer_surface_v1_destroy(s.layer);
    if(s.toplevel)xdg_toplevel_destroy(s.toplevel);
    if(s.xdg)xdg_surface_destroy(s.xdg);
    wl_surface_destroy(s.surface);
    /* The registry binds layer-shell v1: its destructor request is v3.
     * Retire this v1 proxy locally; the explicit layer/surface destroy and
     * connection close retire server objects without a higher-version request. */
    if(s.layer_shell)wl_proxy_destroy((struct wl_proxy *)s.layer_shell);
    if(s.wm)xdg_wm_base_destroy(s.wm);
    wl_output_destroy(s.output);wl_shm_destroy(s.shm);wl_compositor_destroy(s.compositor);wl_registry_destroy(registry);
    wl_display_flush(display);wl_display_disconnect(display);
    return 0;
}
