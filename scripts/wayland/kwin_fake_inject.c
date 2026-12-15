#include <stdio.h>
#include <stdlib.h>
#include <stdint.h>
#include <string.h>
#include <unistd.h>
#include <fcntl.h>
#include <wayland-client.h>
#include "fake-input-client-protocol.h"

static struct wl_display *display;
static struct org_kde_kwin_fake_input *fake;

static void global_add(void *data, struct wl_registry *reg, uint32_t name,
                       const char *iface, uint32_t version) {
    (void)data;
    if (strcmp(iface, org_kde_kwin_fake_input_interface.name) == 0) {
        uint32_t v = version < 6 ? version : 6;
        fake = wl_registry_bind(reg, name, &org_kde_kwin_fake_input_interface, v);
    }
}
static void global_remove(void *data, struct wl_registry *reg, uint32_t name) {
    (void)data; (void)reg; (void)name;
}
static const struct wl_registry_listener reg_listener = { global_add, global_remove };

static void flush(void) { wl_display_flush(display); }
static void wait_ms(int ms) { usleep((useconds_t)ms * 1000u); }

int main(int argc, char **argv) {
    const char *fifo = argc > 1 ? argv[1] : "/tmp/kwin-fake.fifo";
    display = wl_display_connect(NULL);
    if (!display) { fprintf(stderr, "wl_display_connect failed\n"); return 1; }
    struct wl_registry *reg = wl_display_get_registry(display);
    wl_registry_add_listener(reg, &reg_listener, NULL);
    wl_display_roundtrip(display);
    if (!fake) { fprintf(stderr, "org_kde_kwin_fake_input missing\n"); return 2; }
    org_kde_kwin_fake_input_authenticate(fake, "xtervo-e2e", "wayland dnd test");
    flush();
    int fd = open(fifo, O_RDWR);
    if (fd < 0) { perror("open fifo"); return 3; }
    fprintf(stderr, "kwin_fake_inject ready fifo=%s\n", fifo);
    char buf[4096]; size_t used = 0;
    for (;;) {
        ssize_t n = read(fd, buf + used, sizeof(buf) - used - 1);
        if (n <= 0) { if (n < 0) usleep(10000); continue; }
        used += (size_t)n; buf[used] = 0;
        char *line = buf;
        for (;;) {
            char *nl = strchr(line, '\n');
            if (!nl) break;
            *nl = 0;
            char cmd[32]; int a = 0, b = 0;
            if (sscanf(line, "%31s %d %d", cmd, &a, &b) >= 1) {
                if (strcmp(cmd, "move") == 0) {
                    org_kde_kwin_fake_input_pointer_motion_absolute(
                        fake, wl_fixed_from_int(a), wl_fixed_from_int(b));
                    flush(); wait_ms(90);
                } else if (strcmp(cmd, "down") == 0) {
                    org_kde_kwin_fake_input_button(fake, 0x110, 1);
                    flush(); wait_ms(120);
                } else if (strcmp(cmd, "up") == 0) {
                    org_kde_kwin_fake_input_button(fake, 0x110, 0);
                    flush(); wait_ms(120);
                } else if (strcmp(cmd, "keydown") == 0) {
                    org_kde_kwin_fake_input_keyboard_keysym(fake, (uint32_t)a, 1);
                    flush(); wait_ms(80);
                } else if (strcmp(cmd, "keyup") == 0) {
                    org_kde_kwin_fake_input_keyboard_keysym(fake, (uint32_t)a, 0);
                    flush(); wait_ms(80);
                } else if (strcmp(cmd, "sleep") == 0) {
                    wait_ms(a);
                }
            }
            line = nl + 1;
        }
        size_t rem = (size_t)(buf + used - line);
        memmove(buf, line, rem); used = rem;
    }
}
