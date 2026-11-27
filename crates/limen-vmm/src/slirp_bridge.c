#include <arpa/inet.h>
#include <errno.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#include <libslirp.h>

#define LIMEN_MAX_POLL_FDS 1024

typedef ssize_t (*limen_send_packet_cb)(const uint8_t *data, size_t len, void *opaque);

struct LimenSlirp {
    Slirp *slirp;
    SlirpConfig config;
    SlirpCb callbacks;
    limen_send_packet_cb send_packet;
    void *opaque;
};

struct LimenPollState {
    struct pollfd fds[LIMEN_MAX_POLL_FDS];
    int count;
};

static ssize_t limen_send_packet(const void *buf, size_t len, void *opaque) {
    struct LimenSlirp *state = opaque;
    if (!state || !state->send_packet) {
        return -1;
    }
    return state->send_packet(buf, len, state->opaque);
}

static void limen_guest_error(const char *message, void *opaque) {
    (void)opaque;
    if (message) {
        fprintf(stderr, "libslirp guest error: %s\n", message);
    }
}

static int64_t limen_clock_get_ns(void *opaque) {
    (void)opaque;
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts) != 0) {
        return 0;
    }
    return (int64_t)ts.tv_sec * 1000000000LL + ts.tv_nsec;
}

static void limen_register_poll_socket(slirp_os_socket socket, void *opaque) {
    (void)socket;
    (void)opaque;
}

static void limen_unregister_poll_socket(slirp_os_socket socket, void *opaque) {
    (void)socket;
    (void)opaque;
}

static void limen_notify(void *opaque) {
    (void)opaque;
}

static int limen_add_poll(slirp_os_socket fd, int events, void *opaque) {
    struct LimenPollState *state = opaque;
    if (!state || state->count >= LIMEN_MAX_POLL_FDS) {
        return -1;
    }

    short poll_events = 0;
    if (events & SLIRP_POLL_IN) {
        poll_events |= POLLIN;
    }
    if (events & SLIRP_POLL_OUT) {
        poll_events |= POLLOUT;
    }
    if (events & SLIRP_POLL_PRI) {
        poll_events |= POLLPRI;
    }

    const int index = state->count++;
    state->fds[index].fd = fd;
    state->fds[index].events = poll_events;
    state->fds[index].revents = 0;
    return index;
}

static int limen_get_revents(int index, void *opaque) {
    struct LimenPollState *state = opaque;
    if (!state || index < 0 || index >= state->count) {
        return 0;
    }

    const short revents = state->fds[index].revents;
    int events = 0;
    if (revents & POLLIN) {
        events |= SLIRP_POLL_IN;
    }
    if (revents & POLLOUT) {
        events |= SLIRP_POLL_OUT;
    }
    if (revents & POLLPRI) {
        events |= SLIRP_POLL_PRI;
    }
    if (revents & (POLLERR | POLLNVAL)) {
        events |= SLIRP_POLL_ERR;
    }
    if (revents & POLLHUP) {
        events |= SLIRP_POLL_HUP;
    }
    return events;
}

static int set_ipv4(struct in_addr *address, const char *text) {
    return inet_pton(AF_INET, text, address) == 1;
}

struct LimenSlirp *limen_slirp_new(limen_send_packet_cb send_packet,
                                         void *opaque) {
    struct LimenSlirp *state = calloc(1, sizeof(*state));
    if (!state) {
        return NULL;
    }

    state->send_packet = send_packet;
    state->opaque = opaque;

    /*
     * libslirp's restricted mode would cut off the Internet too. The
     * destination policy (Mac loopback, LAN, link-local and metadata blocked,
     * local network opt-in) runs on every guest frame before slirp_input in
     * src/virtio/slirp.rs; see limen_core::guest_network. Keep the
     * addresses below in step with the NAT_* constants there.
     */
    state->config.version = 6;
    state->config.restricted = 0;
    state->config.in_enabled = true;
    state->config.in6_enabled = false;
    state->config.disable_host_loopback = true;
    state->config.enable_emu = false;

    if (!set_ipv4(&state->config.vnetwork, "10.0.2.0") ||
        !set_ipv4(&state->config.vnetmask, "255.255.255.0") ||
        !set_ipv4(&state->config.vhost, "10.0.2.2") ||
        !set_ipv4(&state->config.vdhcp_start, "10.0.2.15") ||
        !set_ipv4(&state->config.vnameserver, "10.0.2.3")) {
        free(state);
        return NULL;
    }

    state->callbacks.send_packet = limen_send_packet;
    state->callbacks.guest_error = limen_guest_error;
    state->callbacks.clock_get_ns = limen_clock_get_ns;
    state->callbacks.notify = limen_notify;
    state->callbacks.register_poll_socket = limen_register_poll_socket;
    state->callbacks.unregister_poll_socket = limen_unregister_poll_socket;

    state->slirp = slirp_new(&state->config, &state->callbacks, state);
    if (!state->slirp) {
        free(state);
        return NULL;
    }

    return state;
}

void limen_slirp_free(struct LimenSlirp *state) {
    if (!state) {
        return;
    }
    if (state->slirp) {
        slirp_cleanup(state->slirp);
    }
    free(state);
}

/* Deliberately no caller-supplied address, protocol or guest endpoint. */
int limen_slirp_forward_ssh(struct LimenSlirp *state, uint16_t port) {
    struct in_addr host, guest;
    if (!state || !state->slirp || !port ||
        !set_ipv4(&host, "127.0.0.1") || !set_ipv4(&guest, "10.0.2.15")) {
        return EINVAL;
    }
    errno = 0;
    if (slirp_add_hostfwd(state->slirp, 0, host, port, guest, 22) != 0) {
        return errno ? errno : EADDRINUSE;
    }
    return 0;
}

int limen_slirp_input(struct LimenSlirp *state,
                         const uint8_t *packet,
                         size_t length) {
    if (!state || !state->slirp || !packet || length > INT32_MAX) {
        return EINVAL;
    }
    slirp_input(state->slirp, packet, (int)length);
    return 0;
}

int limen_slirp_poll(struct LimenSlirp *state) {
    if (!state || !state->slirp) {
        return EINVAL;
    }

    struct LimenPollState poll_state;
    memset(&poll_state, 0, sizeof(poll_state));

    uint32_t timeout = 0;
    slirp_pollfds_fill_socket(state->slirp, &timeout, limen_add_poll, &poll_state);

    int result = 0;
    if (poll_state.count > 0) {
        result = poll(poll_state.fds, (nfds_t)poll_state.count, 0);
        if (result < 0) {
            if (errno == EINTR) {
                return 0;
            }
            return errno;
        }
    }

    slirp_pollfds_poll(state->slirp, 0, limen_get_revents, &poll_state);
    return 0;
}

const char *limen_slirp_version(void) {
    return slirp_version_string();
}
