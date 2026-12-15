#include <stdio.h>
#include <stdlib.h>
#include <stdint.h>
#include <string.h>
#include <time.h>
#include <unistd.h>
#include <wayland-client.h>
#include "wlr-virtual-pointer-unstable-v1-client-protocol.h"

static struct wl_display *display;
static struct zwlr_virtual_pointer_manager_v1 *manager;
static struct zwlr_virtual_pointer_v1 *vptr;
static uint32_t W = 1280, H = 800;

static uint32_t now_ms(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint32_t)(ts.tv_sec * 1000u + ts.tv_nsec / 1000000u);
}
static void global_add(void *data, struct wl_registry *reg, uint32_t name,
                       const char *iface, uint32_t version) {
    (void)data;
    if (strcmp(iface, zwlr_virtual_pointer_manager_v1_interface.name) == 0) {
        manager = wl_registry_bind(reg, name, &zwlr_virtual_pointer_manager_v1_interface,
                                   version < 1 ? version : 1);
    }
}
static void global_remove(void *data, struct wl_registry *reg, uint32_t name) {
    (void)data; (void)reg; (void)name;
}
static const struct wl_registry_listener reg_listener = { global_add, global_remove };

static void move_abs(int x, int y) {
    zwlr_virtual_pointer_v1_motion_absolute(vptr, now_ms(), (uint32_t)x, (uint32_t)y, W, H);
    zwlr_virtual_pointer_v1_frame(vptr);
    wl_display_flush(display);
    usleep(90000);
}
static void button(int down) {
    zwlr_virtual_pointer_v1_button(vptr, now_ms(), 0x110, down ? 1 : 0);
    zwlr_virtual_pointer_v1_frame(vptr);
    wl_display_flush(display);
    usleep(120000);
}

int main(int argc, char **argv) {
    for (int i = 1; i + 2 < argc + 1 && i + 2 <= argc; i++) {
        if (strcmp(argv[i], "--size") == 0 && i + 2 < argc + 1) {
            W = (uint32_t)atoi(argv[i+1]);
            H = (uint32_t)atoi(argv[i+2]);
            i += 2;
        }
    }
    display = wl_display_connect(NULL);
    if (!display) { fprintf(stderr, "wl_display_connect failed\n"); return 1; }
    struct wl_registry *reg = wl_display_get_registry(display);
    wl_registry_add_listener(reg, &reg_listener, NULL);
    wl_display_roundtrip(display);
    if (!manager) { fprintf(stderr, "zwlr_virtual_pointer_manager_v1 missing\n"); return 2; }
    vptr = zwlr_virtual_pointer_manager_v1_create_virtual_pointer(manager, NULL);
    wl_display_flush(display);
    char line[256];
    while (fgets(line, sizeof(line), stdin)) {
        char cmd[32]; int a = 0, b = 0;
        if (sscanf(line, "%31s %d %d", cmd, &a, &b) < 1) continue;
        if (strcmp(cmd, "move") == 0) move_abs(a, b);
        else if (strcmp(cmd, "down") == 0) button(1);
        else if (strcmp(cmd, "up") == 0) button(0);
        else if (strcmp(cmd, "sleep") == 0) usleep((useconds_t)a * 1000u);
        else if (strcmp(cmd, "siz") == 0) { W = (uint32_t)a; H = (uint32_t)b; }
    }
    wl_display_roundtrip(display);
    zwlr_virtual_pointer_v1_destroy(vptr);
    wl_display_flush(display);
    wl_display_disconnect(display);
    return 0;
}
