#define _GNU_SOURCE

#include <errno.h>
#include <fcntl.h>
#include <linux/input.h>
#include <poll.h>
#include <stdbool.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

struct device_state {
    const char *name;
    int fd;
    bool expected;
};

static int open_named(struct device_state *states, size_t count) {
    char path[64];
    char name[128];

    for (int index = 0; index < 32; index++) {
        snprintf(path, sizeof(path), "/dev/input/event%d", index);
        int fd = open(path, O_RDONLY | O_NONBLOCK | O_CLOEXEC);
        if (fd < 0) {
            continue;
        }
        memset(name, 0, sizeof(name));
        if (ioctl(fd, EVIOCGNAME(sizeof(name)), name) < 0) {
            close(fd);
            continue;
        }
        for (size_t state = 0; state < count; state++) {
            if (strcmp(name, states[state].name) == 0 && states[state].fd < 0) {
                states[state].fd = fd;
                fd = -1;
                break;
            }
        }
        if (fd >= 0) {
            close(fd);
        }
    }

    for (size_t index = 0; index < count; index++) {
        if (states[index].fd < 0) {
            fprintf(stderr, "missing input device: %s\n", states[index].name);
            return 1;
        }
    }
    return 0;
}

static void observe(struct device_state *state, const struct input_event *event) {
    if (strcmp(state->name, "Limen Keyboard") == 0 &&
        event->type == EV_KEY && event->code == KEY_A && event->value == 1) {
        state->expected = true;
    } else if (strcmp(state->name, "Limen Relative Pointer") == 0 &&
               event->type == EV_REL && event->code == REL_X && event->value == 17) {
        state->expected = true;
    } else if (strcmp(state->name, "Limen Gamepad") == 0 &&
               event->type == EV_ABS && event->code == ABS_X && event->value == 1234) {
        state->expected = true;
    }
}

int main(void) {
    struct device_state states[] = {
        {.name = "Limen Keyboard", .fd = -1, .expected = false},
        {.name = "Limen Relative Pointer", .fd = -1, .expected = false},
        {.name = "Limen Gamepad", .fd = -1, .expected = false},
    };
    const size_t count = sizeof(states) / sizeof(states[0]);
    if (open_named(states, count) != 0) {
        return 1;
    }

    puts("LIMEN_INPUT_READY");
    fflush(stdout);

    struct pollfd pollfds[count];
    for (size_t index = 0; index < count; index++) {
        pollfds[index].fd = states[index].fd;
        pollfds[index].events = POLLIN;
        pollfds[index].revents = 0;
    }

    for (int attempt = 0; attempt < 50; attempt++) {
        int ready = poll(pollfds, count, 100);
        if (ready < 0 && errno != EINTR) {
            perror("poll");
            return 1;
        }
        for (size_t index = 0; index < count; index++) {
            if ((pollfds[index].revents & POLLIN) == 0) {
                continue;
            }
            struct input_event events[16];
            ssize_t bytes = read(states[index].fd, events, sizeof(events));
            if (bytes < 0 && errno != EAGAIN) {
                perror("read");
                return 1;
            }
            if (bytes <= 0) {
                continue;
            }
            size_t event_count = (size_t)bytes / sizeof(events[0]);
            for (size_t event = 0; event < event_count; event++) {
                observe(&states[index], &events[event]);
            }
        }
        if (states[0].expected && states[1].expected && states[2].expected) {
            puts("LIMEN_INPUT_OK");
            return 0;
        }
    }

    fprintf(stderr, "input event timeout: keyboard=%d pointer=%d gamepad=%d\n",
            states[0].expected, states[1].expected, states[2].expected);
    return 1;
}
