// Limen's app-private XPC bridge. The service is a capability broker only:
// Home owns the presentation IOSurfaces, the VMM receives only those exact
// capabilities, and frame/input state is bounded to one active app session.

#include <CoreFoundation/CoreFoundation.h>
#include <IOSurface/IOSurface.h>
#include <dispatch/dispatch.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <poll.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>
#include <xpc/xpc.h>

enum {
    LIMEN_XPC_OK = 0,
    LIMEN_XPC_BAD_REPLY = 1,
    LIMEN_XPC_NO_REPLY = 2,
    LIMEN_XPC_TIMED_OUT = 3,
    LIMEN_XPC_INVALID_ARGUMENT = 4,
    LIMEN_XPC_SESSION_NOT_REGISTERED = 5,
    LIMEN_XPC_SLOT_OUT_OF_RANGE = 6,
    LIMEN_XPC_SURFACE_EXPORT_FAILED = 7,
    LIMEN_XPC_SESSION_MISMATCH = 8,
};

enum {
    MAX_SLOTS = 3,
    MIN_SLOTS = 2,
    MAX_SESSION = 128,
    MAX_CONFIGURATION = 512,
    /* Ordinary input may use MAX_EVENTS - RELIABLE_EVENT_RESERVE entries. The
       reserve is for releases and focus/visibility state, so a guest stall
       can never make Home's release-all or focus loss bounce (VM-07).
       Releases are only queued for codes with a queued or delivered press,
       so at most MAX_TRACKED_KEYS + MAX_TRACKED_BUTTONS of them can wait. */
    MAX_EVENTS = 512,
    RELIABLE_EVENT_RESERVE = 192,
    MAX_TRACKED_KEYS = 128,
    MAX_TRACKED_BUTTONS = 8,
    MAX_CURSOR_EDGE = 64,
    MAX_CURSOR_BYTES = MAX_CURSOR_EDGE * MAX_CURSOR_EDGE * 4,
};

static const char *const OPERATION_KEY = "operation";
static const char *const OPERATION_PING = "ping";
static const char *const OPERATION_SURFACE_ECHO = "surface-echo";
static const char *const OPERATION_REGISTER = "presentation-register";
static const char *const OPERATION_ACQUIRE_SURFACE = "presentation-acquire-surface";
static const char *const OPERATION_SLOT_AVAILABLE = "presentation-slot-available";
static const char *const OPERATION_FRAME_READY = "presentation-frame-ready";
static const char *const OPERATION_POLL_FRAME = "presentation-poll-frame";
static const char *const OPERATION_POLL_HOME = "presentation-poll-home";
static const char *const OPERATION_FRAME_CONSUMED = "presentation-frame-consumed";
static const char *const OPERATION_SEND_EVENT = "presentation-send-event";
static const char *const OPERATION_POLL_VMM_EVENT = "presentation-poll-vmm-event";
static const char *const OPERATION_OPEN_EVENT_WAKE = "presentation-open-event-wake";
static const char *const OPERATION_CURSOR_UPDATE = "presentation-cursor-update";
static const char *const OPERATION_CURSOR_MOVE = "presentation-cursor-move";
static const char *const OPERATION_CURSOR_CLEAR = "presentation-cursor-clear";
static const char *const OPERATION_POLL_CURSOR = "presentation-poll-cursor";
static const char *const OPERATION_UNREGISTER = "presentation-unregister";
static const char *const OPERATION_CLEAR = "presentation-clear";
static const char *const CLEARED_KEY = "cleared";
static const char *const STATUS_KEY = "status";
static const char *const STATUS_READY = "ready";
static const char *const STATUS_ERROR = "error";
static const char *const ERROR_CODE_KEY = "error-code";
static const char *const PID_KEY = "pid";
static const char *const SURFACE_KEY = "surface";
static const char *const SESSION_KEY = "session";
static const char *const CONFIGURATION_KEY = "configuration";
static const char *const WIDTH_KEY = "width";
static const char *const HEIGHT_KEY = "height";
static const char *const SLOT_KEY = "slot";
static const char *const COUNT_KEY = "count";
static const char *const GENERATION_KEY = "generation";
static const char *const SOURCE_X_KEY = "source-x";
static const char *const SOURCE_Y_KEY = "source-y";
static const char *const SOURCE_WIDTH_KEY = "source-width";
static const char *const SOURCE_HEIGHT_KEY = "source-height";
static const char *const HAS_KEY = "has";
static const char *const HAS_FRAME_KEY = "has-frame";
static const char *const HAS_CURSOR_KEY = "has-cursor";
static const char *const AVAILABLE_KEY = "available";
static const char *const KIND_KEY = "kind";
static const char *const A_KEY = "a";
static const char *const B_KEY = "b";
static const char *const C_KEY = "c";
static const char *const HOT_X_KEY = "hot-x";
static const char *const HOT_Y_KEY = "hot-y";
static const char *const CURSOR_WIDTH_KEY = "cursor-width";
static const char *const CURSOR_HEIGHT_KEY = "cursor-height";
static const char *const X_KEY = "x";
static const char *const Y_KEY = "y";
static const char *const PIXELS_KEY = "pixels";
static const char *const EVENT_WAKE_FD_KEY = "event-wake-fd";
static const int64_t PING_TIMEOUT_NANOSECONDS = 5LL * NSEC_PER_SEC;
/* Shorter than the VMM relay's 5 s Mach deadline (mach_relay.c
   RELAY_TIMEOUT_MS), so a relayed call reports the broker timeout to the VMM
   before the VMM gives up on Home itself. */
static const int64_t BROKER_REQUEST_TIMEOUT_NANOSECONDS = 4LL * NSEC_PER_SEC;

typedef struct {
    uint32_t slot;
    uint64_t generation;
    uint32_t width;
    uint32_t height;
    uint32_t source_x;
    uint32_t source_y;
    uint32_t source_width;
    uint32_t source_height;
} LimenRawFrame;

typedef struct {
    uint32_t kind;
    int32_t a;
    int32_t b;
    int32_t c;
} LimenRawEvent;

typedef struct {
    uint32_t kind;
    uint32_t width;
    uint32_t height;
    uint32_t hot_x;
    uint32_t hot_y;
    uint32_t x;
    uint32_t y;
    uint32_t pixel_bytes;
} LimenRawCursor;

typedef struct {
    IOSurfaceRef surface;
    uint64_t generation;
    uint64_t last_consumed_generation;
    uint64_t order;
    int pending;
    int delivered;
    char configuration[MAX_CONFIGURATION + 1];
    LimenRawFrame frame;
} PresentationSlot;

typedef struct {
    int registered;
    int cleared;
    char session[MAX_SESSION + 1];
    uint32_t width;
    uint32_t height;
    size_t slot_count;
    PresentationSlot slots[MAX_SLOTS];
    uint64_t next_order;
    LimenRawEvent events[MAX_EVENTS];
    size_t event_head;
    size_t event_count;
    /* Keys/buttons whose press was accepted and whose release was not; the
       guest sees the same transitions in the same order. */
    uint64_t held_keys[MAX_TRACKED_KEYS / 64];
    uint32_t held_buttons;
    /* Close is user intent, not ordered input: it is a sticky bit like
       released_slots and can never be rejected by a full queue. */
    int close_requested;
    uint32_t released_slots;
    LimenRawCursor cursor;
    uint8_t cursor_pixels[MAX_CURSOR_BYTES];
    size_t cursor_pixel_bytes;
    int cursor_dirty;
} PresentationState;

typedef struct {
    xpc_connection_t connection;
} PresentationClient;

static pthread_mutex_t presentation_lock = PTHREAD_MUTEX_INITIALIZER;
typedef struct {
    int reader;
    int writer;
    int readable;
} EventWake;

/* The broker changes the pipe's readiness with the queue under the same lock.
   The VMM waits for readiness and reads event contents over the existing RPC. */
static EventWake event_wake = {.reader = -1, .writer = -1};

static void invalidate_unpublished_frames(PresentationState *state) {
    state->cleared = 1;
    state->cursor.kind = 3;
    state->cursor_dirty = 1;
    for (size_t index = 0; index < state->slot_count; ++index) {
        PresentationSlot *slot = &state->slots[index];
        if (slot->pending && !slot->delivered) {
            slot->pending = 0;
            slot->last_consumed_generation = slot->generation;
            state->released_slots |= 1u << index;
        }
    }
}

// Native unit-test seam: exercises the production retirement function using
// local metadata, without a service, IOSurface, app window or global state.
int limen_xpc_test_clear_retirement(int pending, int delivered,
                                      uint64_t *consumed, uint32_t *released) {
    PresentationState state = {0};
    state.slot_count = 1;
    state.slots[0].pending = pending;
    state.slots[0].delivered = delivered;
    state.slots[0].generation = 7;
    state.slots[0].last_consumed_generation = 3;
    invalidate_unpublished_frames(&state);
    invalidate_unpublished_frames(&state);
    *consumed = state.slots[0].last_consumed_generation;
    *released = state.released_slots;
    return state.slots[0].pending;
}
static PresentationState presentation = {0};

static IOSurfaceRef create_bgra_surface(uint32_t width, uint32_t height) {
    if (width == 0 || height == 0 || width > INT32_MAX / 8 || height > INT32_MAX) {
        return NULL;
    }
    // Metal wraps these surfaces as textures and rejects rows its GPU can't
    // address: 1470 px (a 13.6-inch Air at standard scale) gives 5880 bytes,
    // which aborts on an M2. Let IOSurface pick the row alignment.
    size_t row = IOSurfaceAlignProperty(kIOSurfaceBytesPerRow, (size_t)width * 4);
    if (row < (size_t)width * 4 || row > INT32_MAX) {
        return NULL;
    }
    int32_t values[] = {
        (int32_t)width,
        (int32_t)height,
        0x42475241, // 'BGRA'
        4,
        (int32_t)row,
    };
    const CFStringRef keys[] = {
        kIOSurfaceWidth,
        kIOSurfaceHeight,
        kIOSurfacePixelFormat,
        kIOSurfaceBytesPerElement,
        kIOSurfaceBytesPerRow,
    };
    CFNumberRef numbers[sizeof(values) / sizeof(values[0])] = {NULL};
    for (size_t index = 0; index < sizeof(values) / sizeof(values[0]); ++index) {
        numbers[index] = CFNumberCreate(NULL, kCFNumberSInt32Type, &values[index]);
        if (numbers[index] == NULL) {
            while (index > 0) {
                --index;
                CFRelease(numbers[index]);
            }
            return NULL;
        }
    }
    const void *dictionary_values[sizeof(numbers) / sizeof(numbers[0])];
    for (size_t index = 0; index < sizeof(numbers) / sizeof(numbers[0]); ++index) {
        dictionary_values[index] = numbers[index];
    }
    CFDictionaryRef properties = CFDictionaryCreate(
        NULL, (const void **)keys, dictionary_values,
        (CFIndex)(sizeof(keys) / sizeof(keys[0])),
        &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks);
    for (size_t index = 0; index < sizeof(numbers) / sizeof(numbers[0]); ++index) {
        CFRelease(numbers[index]);
    }
    if (properties == NULL) {
        return NULL;
    }
    IOSurfaceRef surface = IOSurfaceCreate(properties);
    CFRelease(properties);
    return surface;
}

void *limen_xpc_create_bgra_surface(uint32_t width, uint32_t height) {
    return create_bgra_surface(width, height);
}

void limen_xpc_release_surface(void *surface) {
    if (surface != NULL) {
        CFRelease((IOSurfaceRef)surface);
    }
}

static int valid_name(const char *value, size_t max_length) {
    if (value == NULL) {
        return 0;
    }
    size_t length = strnlen(value, max_length + 1);
    return length > 0 && length <= max_length;
}

static int session_matches_locked(const char *session) {
    return presentation.registered && valid_name(session, MAX_SESSION) &&
           strcmp(session, presentation.session) == 0;
}

static void close_event_wake(EventWake *wake) {
    if (wake->writer >= 0) close(wake->writer);
    if (wake->reader >= 0) close(wake->reader);
    *wake = (EventWake){.reader = -1, .writer = -1};
}

static int open_event_wake(EventWake *wake) {
    int ends[2];
    if (pipe(ends) < 0) return -1;
    *wake = (EventWake){.reader = ends[0], .writer = ends[1]};
    if (fcntl(ends[0], F_SETFD, FD_CLOEXEC) < 0 ||
        fcntl(ends[0], F_SETFL, O_NONBLOCK) < 0 ||
        fcntl(ends[1], F_SETFD, FD_CLOEXEC) < 0 ||
        fcntl(ends[1], F_SETFL, O_NONBLOCK) < 0 ||
        fcntl(ends[1], F_SETNOSIGPIPE, 1) < 0) {
        close_event_wake(wake);
        return -1;
    }
    return 0;
}

static void clear_presentation_locked(void) {
    close_event_wake(&event_wake);
    for (size_t index = 0; index < presentation.slot_count; ++index) {
        if (presentation.slots[index].surface != NULL) {
            CFRelease(presentation.slots[index].surface);
        }
    }
    memset(&presentation, 0, sizeof(presentation));
}

static void sync_event_wake_locked(EventWake *wake, const PresentationState *state) {
    int pending = state->released_slots != 0 || state->close_requested || state->event_count != 0;
    if (wake->writer < 0 || wake->readable == pending) return;
    uint8_t byte = 1;
    ssize_t count;
    do {
        count = pending ? write(wake->writer, &byte, 1) : read(wake->reader, &byte, 1);
    } while (count < 0 && errno == EINTR);
    if (count == 1) {
        wake->readable = pending;
    } else {
        // A broken notification must wake the child so it can resume polling.
        close_event_wake(wake);
    }
}

static void surface_key(char *buffer, size_t capacity, size_t slot) {
    (void)snprintf(buffer, capacity, "surface-%zu", slot);
}

/* One outstanding broker reply. The waiter and the libxpc reply handler each
   own one reference, so a reply that arrives after the waiter's deadline is
   released by the handler instead of touching freed caller state. libxpc
   always invokes the handler, with an error object if the connection is
   cancelled, so disconnect also retires abandoned waits. */
typedef struct {
    pthread_mutex_t lock;
    dispatch_semaphore_t done;
    xpc_object_t reply;
    int abandoned;
    int references;
} ReplyWait;

static void reply_wait_release(ReplyWait *wait) {
    pthread_mutex_lock(&wait->lock);
    int remaining = --wait->references;
    pthread_mutex_unlock(&wait->lock);
    if (remaining != 0) {
        return;
    }
    if (wait->reply != NULL) {
        xpc_release(wait->reply);
    }
    dispatch_release(wait->done);
    pthread_mutex_destroy(&wait->lock);
    free(wait);
}

static xpc_object_t timed_out_reply(void) {
    xpc_object_t reply = xpc_dictionary_create(NULL, NULL, 0);
    if (reply != NULL) {
        xpc_dictionary_set_string(reply, STATUS_KEY, STATUS_ERROR);
        xpc_dictionary_set_int64(reply, ERROR_CODE_KEY, LIMEN_XPC_TIMED_OUT);
    }
    return reply;
}

/* Every broker request has a finite deadline (SAFE-04). A broker that stays
   alive but stops answering must not wedge Home's relay worker, its
   shutdown join, or the VMM coordinator. A late reply is discarded; the
   caller sees LIMEN_XPC_TIMED_OUT and decides whether the session survives. */
static xpc_object_t send_sync(PresentationClient *client, xpc_object_t request) {
    if (client == NULL || client->connection == NULL || request == NULL) {
        return NULL;
    }
    ReplyWait *wait = calloc(1, sizeof(*wait));
    if (wait == NULL) {
        return NULL;
    }
    if (pthread_mutex_init(&wait->lock, NULL) != 0) {
        free(wait);
        return NULL;
    }
    wait->done = dispatch_semaphore_create(0);
    if (wait->done == NULL) {
        pthread_mutex_destroy(&wait->lock);
        free(wait);
        return NULL;
    }
    wait->references = 2;
    xpc_connection_send_message_with_reply(
        client->connection, request,
        dispatch_get_global_queue(QOS_CLASS_USER_INTERACTIVE, 0),
        ^(xpc_object_t reply) {
            pthread_mutex_lock(&wait->lock);
            if (!wait->abandoned && reply != NULL) {
                wait->reply = xpc_retain(reply);
            }
            pthread_mutex_unlock(&wait->lock);
            dispatch_semaphore_signal(wait->done);
            reply_wait_release(wait);
        });
    (void)dispatch_semaphore_wait(
        wait->done, dispatch_time(DISPATCH_TIME_NOW, BROKER_REQUEST_TIMEOUT_NANOSECONDS));
    pthread_mutex_lock(&wait->lock);
    xpc_object_t reply = wait->reply;
    wait->reply = NULL;
    wait->abandoned = 1;
    pthread_mutex_unlock(&wait->lock);
    reply_wait_release(wait);
    return reply != NULL ? reply : timed_out_reply();
}

static int ready_reply(xpc_object_t reply) {
    if (reply == NULL || xpc_get_type(reply) != XPC_TYPE_DICTIONARY) {
        return LIMEN_XPC_NO_REPLY;
    }
    const char *status = xpc_dictionary_get_string(reply, STATUS_KEY);
    if (status != NULL && strcmp(status, STATUS_READY) == 0) {
        return LIMEN_XPC_OK;
    }
    int64_t error_code = xpc_dictionary_get_int64(reply, ERROR_CODE_KEY);
    if (error_code == LIMEN_XPC_TIMED_OUT ||
        (error_code >= LIMEN_XPC_SESSION_NOT_REGISTERED &&
         error_code <= LIMEN_XPC_SESSION_MISMATCH)) {
        return (int)error_code;
    }
    return LIMEN_XPC_BAD_REPLY;
}

void *limen_xpc_presentation_connect(const char *service_name) {
    if (!valid_name(service_name, 256)) {
        return NULL;
    }
    PresentationClient *client = calloc(1, sizeof(*client));
    if (client == NULL) {
        return NULL;
    }
    client->connection = xpc_connection_create(
        service_name, dispatch_get_global_queue(QOS_CLASS_USER_INTERACTIVE, 0));
    if (client->connection == NULL) {
        free(client);
        return NULL;
    }
    xpc_connection_set_event_handler(client->connection, ^(xpc_object_t event) {
        (void)event;
    });
    xpc_connection_resume(client->connection);
    return client;
}

void limen_xpc_presentation_disconnect(void *opaque) {
    PresentationClient *client = (PresentationClient *)opaque;
    if (client == NULL) {
        return;
    }
    if (client->connection != NULL) {
        xpc_connection_cancel(client->connection);
        xpc_release(client->connection);
    }
    free(client);
}

int64_t limen_xpc_presentation_peer_pid(void *opaque) {
    PresentationClient *client = (PresentationClient *)opaque;
    if (client == NULL || client->connection == NULL) {
        return -1;
    }
    xpc_object_t request = xpc_dictionary_create(NULL, NULL, 0);
    xpc_dictionary_set_string(request, OPERATION_KEY, OPERATION_PING);
    xpc_object_t reply = send_sync(client, request);
    xpc_release(request);
    if (ready_reply(reply) != LIMEN_XPC_OK) {
        if (reply != NULL) {
            xpc_release(reply);
        }
        return -1;
    }
    int64_t pid = xpc_dictionary_get_int64(reply, PID_KEY);
    xpc_release(reply);
    return pid;
}

int limen_xpc_presentation_register(
    void *opaque, const char *session, uint32_t width, uint32_t height,
    void *const *surfaces, size_t count) {
    if (!valid_name(session, MAX_SESSION) || width == 0 || height == 0 ||
        surfaces == NULL || count < MIN_SLOTS || count > MAX_SLOTS) {
        return LIMEN_XPC_INVALID_ARGUMENT;
    }
    PresentationClient *client = (PresentationClient *)opaque;
    xpc_object_t request = xpc_dictionary_create(NULL, NULL, 0);
    xpc_dictionary_set_string(request, OPERATION_KEY, OPERATION_REGISTER);
    xpc_dictionary_set_string(request, SESSION_KEY, session);
    xpc_dictionary_set_uint64(request, WIDTH_KEY, width);
    xpc_dictionary_set_uint64(request, HEIGHT_KEY, height);
    xpc_dictionary_set_uint64(request, COUNT_KEY, count);
    for (size_t index = 0; index < count; ++index) {
        if (surfaces[index] == NULL) {
            xpc_release(request);
            return LIMEN_XPC_INVALID_ARGUMENT;
        }
        xpc_object_t object = IOSurfaceCreateXPCObject((IOSurfaceRef)surfaces[index]);
        if (object == NULL) {
            xpc_release(request);
            return LIMEN_XPC_INVALID_ARGUMENT;
        }
        char key[32];
        surface_key(key, sizeof(key), index);
        xpc_dictionary_set_value(request, key, object);
        xpc_release(object);
    }
    xpc_object_t reply = send_sync(client, request);
    xpc_release(request);
    int status = ready_reply(reply);
    if (reply != NULL) {
        xpc_release(reply);
    }
    return status;
}

int limen_xpc_presentation_open_event_wake(void *opaque, const char *session, int *reader) {
    if (!valid_name(session, MAX_SESSION) || reader == NULL) {
        return LIMEN_XPC_INVALID_ARGUMENT;
    }
    xpc_object_t request = xpc_dictionary_create(NULL, NULL, 0);
    xpc_dictionary_set_string(request, OPERATION_KEY, OPERATION_OPEN_EVENT_WAKE);
    xpc_dictionary_set_string(request, SESSION_KEY, session);
    xpc_object_t reply = send_sync((PresentationClient *)opaque, request);
    xpc_release(request);
    int status = ready_reply(reply);
    if (status == LIMEN_XPC_OK) {
        int fd = xpc_dictionary_dup_fd(reply, EVENT_WAKE_FD_KEY);
        if (fd < 0 || fcntl(fd, F_SETFD, FD_CLOEXEC) < 0) {
            if (fd >= 0) close(fd);
            status = LIMEN_XPC_BAD_REPLY;
        } else {
            *reader = fd;
        }
    }
    if (reply != NULL) xpc_release(reply);
    return status;
}

int limen_xpc_event_wake_claim(int fd) {
    struct stat info;
    int flags = fcntl(fd, F_GETFL);
    if (fd <= STDERR_FILENO || flags < 0 || (flags & O_ACCMODE) != O_RDONLY ||
        fstat(fd, &info) < 0 || !S_ISFIFO(info.st_mode)) {
        return -1;
    }
    return fcntl(fd, F_SETFD, FD_CLOEXEC);
}

int limen_xpc_event_wake_wait(int fd) {
    struct pollfd source = {.fd = fd, .events = POLLIN};
    // Keep a low-rate health probe even if a dead broker cannot signal us.
    int status = poll(&source, 1, 250);
    if (status == 0 || (status < 0 && errno == EINTR)) return 0;
    return status > 0 && (source.revents & POLLIN) &&
           !(source.revents & (POLLHUP | POLLERR | POLLNVAL)) ? 0 : -1;
}

int limen_xpc_presentation_acquire_surface(
    void *opaque, const char *session, uint32_t slot, void **surface,
    uint32_t *width, uint32_t *height) {
    if (!valid_name(session, MAX_SESSION) || surface == NULL || width == NULL ||
        height == NULL || slot >= MAX_SLOTS) {
        return LIMEN_XPC_INVALID_ARGUMENT;
    }
    PresentationClient *client = (PresentationClient *)opaque;
    xpc_object_t request = xpc_dictionary_create(NULL, NULL, 0);
    xpc_dictionary_set_string(request, OPERATION_KEY, OPERATION_ACQUIRE_SURFACE);
    xpc_dictionary_set_string(request, SESSION_KEY, session);
    xpc_dictionary_set_uint64(request, SLOT_KEY, slot);
    xpc_object_t reply = send_sync(client, request);
    xpc_release(request);
    int status = ready_reply(reply);
    if (status == LIMEN_XPC_OK) {
        xpc_object_t object = xpc_dictionary_get_value(reply, SURFACE_KEY);
        IOSurfaceRef imported = object == NULL ? NULL : IOSurfaceLookupFromXPCObject(object);
        if (imported == NULL) {
            status = LIMEN_XPC_BAD_REPLY;
        } else {
            *surface = imported;
            *width = (uint32_t)IOSurfaceGetWidth(imported);
            *height = (uint32_t)IOSurfaceGetHeight(imported);
        }
    }
    if (reply != NULL) {
        xpc_release(reply);
    }
    return status;
}

int limen_xpc_presentation_clear(void *opaque, const char *session) {
    if (!valid_name(session, MAX_SESSION)) return LIMEN_XPC_INVALID_ARGUMENT;
    xpc_object_t request = xpc_dictionary_create(NULL, NULL, 0);
    xpc_dictionary_set_string(request, OPERATION_KEY, OPERATION_CLEAR);
    xpc_dictionary_set_string(request, SESSION_KEY, session);
    xpc_object_t reply = send_sync((PresentationClient *)opaque, request);
    xpc_release(request);
    int status = ready_reply(reply);
    if (reply != NULL) xpc_release(reply);
    return status;
}

int limen_xpc_presentation_slot_available(
    void *opaque, const char *session, uint32_t slot, int32_t *available) {
    if (!valid_name(session, MAX_SESSION) || available == NULL || slot >= MAX_SLOTS) {
        return LIMEN_XPC_INVALID_ARGUMENT;
    }
    PresentationClient *client = (PresentationClient *)opaque;
    xpc_object_t request = xpc_dictionary_create(NULL, NULL, 0);
    xpc_dictionary_set_string(request, OPERATION_KEY, OPERATION_SLOT_AVAILABLE);
    xpc_dictionary_set_string(request, SESSION_KEY, session);
    xpc_dictionary_set_uint64(request, SLOT_KEY, slot);
    xpc_object_t reply = send_sync(client, request);
    xpc_release(request);
    int status = ready_reply(reply);
    if (status == LIMEN_XPC_OK) {
        *available = xpc_dictionary_get_bool(reply, AVAILABLE_KEY) ? 1 : 0;
    }
    if (reply != NULL) {
        xpc_release(reply);
    }
    return status;
}

int limen_xpc_presentation_frame_ready(
    void *opaque, const char *session, const char *configuration, uint32_t slot,
    uint64_t generation, uint32_t width, uint32_t height, uint32_t source_x,
    uint32_t source_y, uint32_t source_width, uint32_t source_height) {
    if (!valid_name(session, MAX_SESSION) || !valid_name(configuration, MAX_CONFIGURATION) ||
        slot >= MAX_SLOTS || generation == 0 || width == 0 || height == 0 ||
        source_width == 0 || source_height == 0 ||
        source_x > UINT32_MAX - source_width || source_y > UINT32_MAX - source_height ||
        source_x + source_width > width || source_y + source_height > height) {
        return LIMEN_XPC_INVALID_ARGUMENT;
    }
    PresentationClient *client = (PresentationClient *)opaque;
    xpc_object_t request = xpc_dictionary_create(NULL, NULL, 0);
    xpc_dictionary_set_string(request, OPERATION_KEY, OPERATION_FRAME_READY);
    xpc_dictionary_set_string(request, SESSION_KEY, session);
    xpc_dictionary_set_string(request, CONFIGURATION_KEY, configuration);
    xpc_dictionary_set_uint64(request, SLOT_KEY, slot);
    xpc_dictionary_set_uint64(request, GENERATION_KEY, generation);
    xpc_dictionary_set_uint64(request, WIDTH_KEY, width);
    xpc_dictionary_set_uint64(request, HEIGHT_KEY, height);
    xpc_dictionary_set_uint64(request, SOURCE_X_KEY, source_x);
    xpc_dictionary_set_uint64(request, SOURCE_Y_KEY, source_y);
    xpc_dictionary_set_uint64(request, SOURCE_WIDTH_KEY, source_width);
    xpc_dictionary_set_uint64(request, SOURCE_HEIGHT_KEY, source_height);
    xpc_object_t reply = send_sync(client, request);
    xpc_release(request);
    int status = ready_reply(reply);
    if (reply != NULL) {
        xpc_release(reply);
    }
    return status;
}

int limen_xpc_presentation_poll_frame(
    void *opaque, const char *session, LimenRawFrame *frame, char *configuration,
    size_t configuration_capacity, int32_t *has_frame) {
    if (!valid_name(session, MAX_SESSION) || frame == NULL || configuration == NULL ||
        configuration_capacity < MAX_CONFIGURATION + 1 || has_frame == NULL) {
        return LIMEN_XPC_INVALID_ARGUMENT;
    }
    PresentationClient *client = (PresentationClient *)opaque;
    xpc_object_t request = xpc_dictionary_create(NULL, NULL, 0);
    xpc_dictionary_set_string(request, OPERATION_KEY, OPERATION_POLL_FRAME);
    xpc_dictionary_set_string(request, SESSION_KEY, session);
    xpc_object_t reply = send_sync(client, request);
    xpc_release(request);
    int status = ready_reply(reply);
    if (status == LIMEN_XPC_OK) {
        *has_frame = xpc_dictionary_get_bool(reply, HAS_KEY) ? 1 : 0;
        if (*has_frame) {
            frame->slot = (uint32_t)xpc_dictionary_get_uint64(reply, SLOT_KEY);
            frame->generation = xpc_dictionary_get_uint64(reply, GENERATION_KEY);
            frame->width = (uint32_t)xpc_dictionary_get_uint64(reply, WIDTH_KEY);
            frame->height = (uint32_t)xpc_dictionary_get_uint64(reply, HEIGHT_KEY);
            frame->source_x = (uint32_t)xpc_dictionary_get_uint64(reply, SOURCE_X_KEY);
            frame->source_y = (uint32_t)xpc_dictionary_get_uint64(reply, SOURCE_Y_KEY);
            frame->source_width = (uint32_t)xpc_dictionary_get_uint64(reply, SOURCE_WIDTH_KEY);
            frame->source_height = (uint32_t)xpc_dictionary_get_uint64(reply, SOURCE_HEIGHT_KEY);
            const char *value = xpc_dictionary_get_string(reply, CONFIGURATION_KEY);
            if (value == NULL || strnlen(value, MAX_CONFIGURATION + 1) > MAX_CONFIGURATION) {
                status = LIMEN_XPC_BAD_REPLY;
            } else {
                snprintf(configuration, configuration_capacity, "%s", value);
            }
        }
    }
    if (reply != NULL) {
        xpc_release(reply);
    }
    return status;
}

int limen_xpc_presentation_poll_home(
    void *opaque, const char *session, LimenRawFrame *frame, char *configuration,
    size_t configuration_capacity, int32_t *has_frame, LimenRawCursor *cursor,
    uint8_t *pixels, size_t pixel_capacity, int32_t *has_cursor, int32_t *cleared) {
    if (!valid_name(session, MAX_SESSION) || frame == NULL || configuration == NULL ||
        configuration_capacity < MAX_CONFIGURATION + 1 || has_frame == NULL ||
        cursor == NULL || pixels == NULL || pixel_capacity < MAX_CURSOR_BYTES ||
        has_cursor == NULL || cleared == NULL) {
        return LIMEN_XPC_INVALID_ARGUMENT;
    }
    PresentationClient *client = (PresentationClient *)opaque;
    xpc_object_t request = xpc_dictionary_create(NULL, NULL, 0);
    xpc_dictionary_set_string(request, OPERATION_KEY, OPERATION_POLL_HOME);
    xpc_dictionary_set_string(request, SESSION_KEY, session);
    xpc_object_t reply = send_sync(client, request);
    xpc_release(request);
    int status = ready_reply(reply);
    if (status == LIMEN_XPC_OK) {
        *has_frame = xpc_dictionary_get_bool(reply, HAS_FRAME_KEY) ? 1 : 0;
        *cleared = xpc_dictionary_get_bool(reply, CLEARED_KEY) ? 1 : 0;
        *has_cursor = xpc_dictionary_get_bool(reply, HAS_CURSOR_KEY) ? 1 : 0;
        if (*has_frame) {
            frame->slot = (uint32_t)xpc_dictionary_get_uint64(reply, SLOT_KEY);
            frame->generation = xpc_dictionary_get_uint64(reply, GENERATION_KEY);
            frame->width = (uint32_t)xpc_dictionary_get_uint64(reply, WIDTH_KEY);
            frame->height = (uint32_t)xpc_dictionary_get_uint64(reply, HEIGHT_KEY);
            frame->source_x = (uint32_t)xpc_dictionary_get_uint64(reply, SOURCE_X_KEY);
            frame->source_y = (uint32_t)xpc_dictionary_get_uint64(reply, SOURCE_Y_KEY);
            frame->source_width = (uint32_t)xpc_dictionary_get_uint64(reply, SOURCE_WIDTH_KEY);
            frame->source_height = (uint32_t)xpc_dictionary_get_uint64(reply, SOURCE_HEIGHT_KEY);
            const char *value = xpc_dictionary_get_string(reply, CONFIGURATION_KEY);
            if (value == NULL || strnlen(value, MAX_CONFIGURATION + 1) > MAX_CONFIGURATION) {
                status = LIMEN_XPC_BAD_REPLY;
            } else {
                snprintf(configuration, configuration_capacity, "%s", value);
            }
        }
        if (status == LIMEN_XPC_OK && *has_cursor) {
            cursor->kind = (uint32_t)xpc_dictionary_get_uint64(reply, KIND_KEY);
            cursor->width = (uint32_t)xpc_dictionary_get_uint64(reply, CURSOR_WIDTH_KEY);
            cursor->height = (uint32_t)xpc_dictionary_get_uint64(reply, CURSOR_HEIGHT_KEY);
            cursor->hot_x = (uint32_t)xpc_dictionary_get_uint64(reply, HOT_X_KEY);
            cursor->hot_y = (uint32_t)xpc_dictionary_get_uint64(reply, HOT_Y_KEY);
            cursor->x = (uint32_t)xpc_dictionary_get_uint64(reply, X_KEY);
            cursor->y = (uint32_t)xpc_dictionary_get_uint64(reply, Y_KEY);
            if (cursor->kind == 1) {
                size_t length = 0;
                const void *data = xpc_dictionary_get_data(reply, PIXELS_KEY, &length);
                if (data == NULL || length > pixel_capacity || length > UINT32_MAX) {
                    status = LIMEN_XPC_BAD_REPLY;
                } else {
                    memcpy(pixels, data, length);
                    cursor->pixel_bytes = (uint32_t)length;
                }
            }
        }
    }
    if (reply != NULL) {
        xpc_release(reply);
    }
    return status;
}

int limen_xpc_presentation_frame_consumed(
    void *opaque, const char *session, uint32_t slot, uint64_t generation) {
    if (!valid_name(session, MAX_SESSION) || slot >= MAX_SLOTS || generation == 0) {
        return LIMEN_XPC_INVALID_ARGUMENT;
    }
    PresentationClient *client = (PresentationClient *)opaque;
    xpc_object_t request = xpc_dictionary_create(NULL, NULL, 0);
    xpc_dictionary_set_string(request, OPERATION_KEY, OPERATION_FRAME_CONSUMED);
    xpc_dictionary_set_string(request, SESSION_KEY, session);
    xpc_dictionary_set_uint64(request, SLOT_KEY, slot);
    xpc_dictionary_set_uint64(request, GENERATION_KEY, generation);
    xpc_object_t reply = send_sync(client, request);
    xpc_release(request);
    int status = ready_reply(reply);
    if (reply != NULL) {
        xpc_release(reply);
    }
    return status;
}

int limen_xpc_presentation_send_event(
    void *opaque, const char *session, uint32_t kind, int32_t a, int32_t b, int32_t c) {
    if (!valid_name(session, MAX_SESSION) || kind < 1 ||
        (kind > 9 && kind != 11 && kind != 12) ||
        (kind == 8 && (a < 0 || a > 32767 || b < 0 || b > 32767)) ||
        (kind == 11 && (a < 0 || a > 3 || b != 0 || c != 0)) ||
        (kind == 12 && ((a != 30 && a != 60 && a != 120) || b != 0 || c != 0))) {
        return LIMEN_XPC_INVALID_ARGUMENT;
    }
    PresentationClient *client = (PresentationClient *)opaque;
    xpc_object_t request = xpc_dictionary_create(NULL, NULL, 0);
    xpc_dictionary_set_string(request, OPERATION_KEY, OPERATION_SEND_EVENT);
    xpc_dictionary_set_string(request, SESSION_KEY, session);
    xpc_dictionary_set_uint64(request, KIND_KEY, kind);
    xpc_dictionary_set_int64(request, A_KEY, a);
    xpc_dictionary_set_int64(request, B_KEY, b);
    xpc_dictionary_set_int64(request, C_KEY, c);
    xpc_object_t reply = send_sync(client, request);
    xpc_release(request);
    int status = ready_reply(reply);
    if (reply != NULL) {
        xpc_release(reply);
    }
    return status;
}

int limen_xpc_presentation_send_event_async(
    void *opaque, const char *session, uint32_t kind, int32_t a, int32_t b, int32_t c) {
    if (!valid_name(session, MAX_SESSION) ||
        !(kind == 2 || kind == 4 || kind == 8) ||
        (kind == 8 && (a < 0 || a > 32767 || b < 0 || b > 32767))) {
        return LIMEN_XPC_INVALID_ARGUMENT;
    }
    PresentationClient *client = (PresentationClient *)opaque;
    if (client == NULL || client->connection == NULL) {
        return LIMEN_XPC_NO_REPLY;
    }
    xpc_object_t request = xpc_dictionary_create(NULL, NULL, 0);
    xpc_dictionary_set_string(request, OPERATION_KEY, OPERATION_SEND_EVENT);
    xpc_dictionary_set_string(request, SESSION_KEY, session);
    xpc_dictionary_set_uint64(request, KIND_KEY, kind);
    xpc_dictionary_set_int64(request, A_KEY, a);
    xpc_dictionary_set_int64(request, B_KEY, b);
    xpc_dictionary_set_int64(request, C_KEY, c);
    xpc_connection_send_message(client->connection, request);
    xpc_release(request);
    return LIMEN_XPC_OK;
}

int limen_xpc_presentation_poll_vmm_event(
    void *opaque, const char *session, LimenRawEvent *event, int32_t *has_event) {
    if (!valid_name(session, MAX_SESSION) || event == NULL || has_event == NULL) {
        return LIMEN_XPC_INVALID_ARGUMENT;
    }
    PresentationClient *client = (PresentationClient *)opaque;
    xpc_object_t request = xpc_dictionary_create(NULL, NULL, 0);
    xpc_dictionary_set_string(request, OPERATION_KEY, OPERATION_POLL_VMM_EVENT);
    xpc_dictionary_set_string(request, SESSION_KEY, session);
    xpc_object_t reply = send_sync(client, request);
    xpc_release(request);
    int status = ready_reply(reply);
    if (status == LIMEN_XPC_OK) {
        *has_event = xpc_dictionary_get_bool(reply, HAS_KEY) ? 1 : 0;
        if (*has_event) {
            event->kind = (uint32_t)xpc_dictionary_get_uint64(reply, KIND_KEY);
            event->a = (int32_t)xpc_dictionary_get_int64(reply, A_KEY);
            event->b = (int32_t)xpc_dictionary_get_int64(reply, B_KEY);
            event->c = (int32_t)xpc_dictionary_get_int64(reply, C_KEY);
        }
    }
    if (reply != NULL) {
        xpc_release(reply);
    }
    return status;
}

int limen_xpc_presentation_cursor_update(
    void *opaque, const char *session, uint32_t width, uint32_t height,
    uint32_t hot_x, uint32_t hot_y, uint32_t x, uint32_t y,
    const uint8_t *pixels, size_t pixel_bytes) {
    size_t expected = (size_t)width * (size_t)height * 4;
    if (!valid_name(session, MAX_SESSION) || width == 0 || height == 0 ||
        width > MAX_CURSOR_EDGE || height > MAX_CURSOR_EDGE || pixels == NULL ||
        pixel_bytes != expected || pixel_bytes > MAX_CURSOR_BYTES ||
        hot_x >= width || hot_y >= height) {
        return LIMEN_XPC_INVALID_ARGUMENT;
    }
    PresentationClient *client = (PresentationClient *)opaque;
    xpc_object_t request = xpc_dictionary_create(NULL, NULL, 0);
    xpc_dictionary_set_string(request, OPERATION_KEY, OPERATION_CURSOR_UPDATE);
    xpc_dictionary_set_string(request, SESSION_KEY, session);
    xpc_dictionary_set_uint64(request, WIDTH_KEY, width);
    xpc_dictionary_set_uint64(request, HEIGHT_KEY, height);
    xpc_dictionary_set_uint64(request, HOT_X_KEY, hot_x);
    xpc_dictionary_set_uint64(request, HOT_Y_KEY, hot_y);
    xpc_dictionary_set_uint64(request, X_KEY, x);
    xpc_dictionary_set_uint64(request, Y_KEY, y);
    xpc_dictionary_set_data(request, PIXELS_KEY, pixels, pixel_bytes);
    xpc_object_t reply = send_sync(client, request);
    xpc_release(request);
    int status = ready_reply(reply);
    if (reply != NULL) {
        xpc_release(reply);
    }
    return status;
}

int limen_xpc_presentation_cursor_move(
    void *opaque, const char *session, uint32_t x, uint32_t y,
    uint32_t hot_x, uint32_t hot_y) {
    if (!valid_name(session, MAX_SESSION)) {
        return LIMEN_XPC_INVALID_ARGUMENT;
    }
    PresentationClient *client = (PresentationClient *)opaque;
    xpc_object_t request = xpc_dictionary_create(NULL, NULL, 0);
    xpc_dictionary_set_string(request, OPERATION_KEY, OPERATION_CURSOR_MOVE);
    xpc_dictionary_set_string(request, SESSION_KEY, session);
    xpc_dictionary_set_uint64(request, X_KEY, x);
    xpc_dictionary_set_uint64(request, Y_KEY, y);
    xpc_dictionary_set_uint64(request, HOT_X_KEY, hot_x);
    xpc_dictionary_set_uint64(request, HOT_Y_KEY, hot_y);
    xpc_object_t reply = send_sync(client, request);
    xpc_release(request);
    int status = ready_reply(reply);
    if (reply != NULL) {
        xpc_release(reply);
    }
    return status;
}

int limen_xpc_presentation_cursor_clear(void *opaque, const char *session) {
    if (!valid_name(session, MAX_SESSION)) {
        return LIMEN_XPC_INVALID_ARGUMENT;
    }
    PresentationClient *client = (PresentationClient *)opaque;
    xpc_object_t request = xpc_dictionary_create(NULL, NULL, 0);
    xpc_dictionary_set_string(request, OPERATION_KEY, OPERATION_CURSOR_CLEAR);
    xpc_dictionary_set_string(request, SESSION_KEY, session);
    xpc_object_t reply = send_sync(client, request);
    xpc_release(request);
    int status = ready_reply(reply);
    if (reply != NULL) {
        xpc_release(reply);
    }
    return status;
}

int limen_xpc_presentation_poll_cursor(
    void *opaque, const char *session, LimenRawCursor *cursor, uint8_t *pixels,
    size_t pixel_capacity, int32_t *has_event) {
    if (!valid_name(session, MAX_SESSION) || cursor == NULL || pixels == NULL ||
        pixel_capacity < MAX_CURSOR_BYTES || has_event == NULL) {
        return LIMEN_XPC_INVALID_ARGUMENT;
    }
    PresentationClient *client = (PresentationClient *)opaque;
    xpc_object_t request = xpc_dictionary_create(NULL, NULL, 0);
    xpc_dictionary_set_string(request, OPERATION_KEY, OPERATION_POLL_CURSOR);
    xpc_dictionary_set_string(request, SESSION_KEY, session);
    xpc_object_t reply = send_sync(client, request);
    xpc_release(request);
    int status = ready_reply(reply);
    if (status == LIMEN_XPC_OK) {
        *has_event = xpc_dictionary_get_bool(reply, HAS_KEY) ? 1 : 0;
        if (*has_event) {
            cursor->kind = (uint32_t)xpc_dictionary_get_uint64(reply, KIND_KEY);
            cursor->width = (uint32_t)xpc_dictionary_get_uint64(reply, WIDTH_KEY);
            cursor->height = (uint32_t)xpc_dictionary_get_uint64(reply, HEIGHT_KEY);
            cursor->hot_x = (uint32_t)xpc_dictionary_get_uint64(reply, HOT_X_KEY);
            cursor->hot_y = (uint32_t)xpc_dictionary_get_uint64(reply, HOT_Y_KEY);
            cursor->x = (uint32_t)xpc_dictionary_get_uint64(reply, X_KEY);
            cursor->y = (uint32_t)xpc_dictionary_get_uint64(reply, Y_KEY);
            if (cursor->kind == 1) {
                size_t length = 0;
                const void *data = xpc_dictionary_get_data(reply, PIXELS_KEY, &length);
                if (data == NULL || length > pixel_capacity || length > UINT32_MAX) {
                    status = LIMEN_XPC_BAD_REPLY;
                } else {
                    memcpy(pixels, data, length);
                    cursor->pixel_bytes = (uint32_t)length;
                }
            }
        }
    }
    if (reply != NULL) {
        xpc_release(reply);
    }
    return status;
}

int limen_xpc_presentation_unregister(void *opaque, const char *session) {
    if (!valid_name(session, MAX_SESSION)) {
        return LIMEN_XPC_INVALID_ARGUMENT;
    }
    PresentationClient *client = (PresentationClient *)opaque;
    xpc_object_t request = xpc_dictionary_create(NULL, NULL, 0);
    xpc_dictionary_set_string(request, OPERATION_KEY, OPERATION_UNREGISTER);
    xpc_dictionary_set_string(request, SESSION_KEY, session);
    xpc_object_t reply = send_sync(client, request);
    xpc_release(request);
    int status = ready_reply(reply);
    if (reply != NULL) {
        xpc_release(reply);
    }
    return status;
}

// Existing synchronous smoke operations retained for bundle qualification.
int limen_xpc_ping_vmm_service(const char *service_name, int32_t *pid) {
    xpc_connection_t connection = xpc_connection_create(
        service_name, dispatch_get_global_queue(QOS_CLASS_UTILITY, 0));
    if (connection == NULL) {
        return LIMEN_XPC_NO_REPLY;
    }
    xpc_connection_set_event_handler(connection, ^(xpc_object_t event) {
        (void)event;
    });
    xpc_connection_resume(connection);
    xpc_object_t request = xpc_dictionary_create(NULL, NULL, 0);
    xpc_dictionary_set_string(request, OPERATION_KEY, OPERATION_PING);
    dispatch_semaphore_t completion = dispatch_semaphore_create(0);
    __block int status = LIMEN_XPC_NO_REPLY;
    __block int32_t service_pid = 0;
    xpc_connection_send_message_with_reply(
        connection, request, dispatch_get_global_queue(QOS_CLASS_UTILITY, 0),
        ^(xpc_object_t reply) {
            if (reply != NULL && xpc_get_type(reply) == XPC_TYPE_DICTIONARY &&
                xpc_dictionary_get_string(reply, STATUS_KEY) != NULL &&
                strcmp(xpc_dictionary_get_string(reply, STATUS_KEY), STATUS_READY) == 0) {
                int64_t received_pid = xpc_dictionary_get_int64(reply, PID_KEY);
                if (received_pid > 0 && received_pid <= INT32_MAX) {
                    service_pid = (int32_t)received_pid;
                    status = LIMEN_XPC_OK;
                } else {
                    status = LIMEN_XPC_BAD_REPLY;
                }
            }
            dispatch_semaphore_signal(completion);
        });
    if (dispatch_semaphore_wait(
            completion,
            dispatch_time(DISPATCH_TIME_NOW, PING_TIMEOUT_NANOSECONDS)) != 0) {
        status = LIMEN_XPC_TIMED_OUT;
    } else if (status == LIMEN_XPC_OK) {
        *pid = service_pid;
    }
    xpc_release(request);
    xpc_connection_cancel(connection);
    xpc_release(connection);
    return status;
}

int limen_xpc_round_trip_surface(
    const char *service_name, uint32_t width, uint32_t height) {
    IOSurfaceRef surface = create_bgra_surface(width, height);
    if (surface == NULL) {
        return LIMEN_XPC_INVALID_ARGUMENT;
    }
    xpc_connection_t connection = xpc_connection_create(
        service_name, dispatch_get_global_queue(QOS_CLASS_UTILITY, 0));
    if (connection == NULL) {
        CFRelease(surface);
        return LIMEN_XPC_NO_REPLY;
    }
    xpc_connection_set_event_handler(connection, ^(xpc_object_t event) {
        (void)event;
    });
    xpc_connection_resume(connection);
    xpc_object_t request = xpc_dictionary_create(NULL, NULL, 0);
    xpc_dictionary_set_string(request, OPERATION_KEY, OPERATION_SURFACE_ECHO);
    xpc_object_t surface_object = IOSurfaceCreateXPCObject(surface);
    xpc_dictionary_set_value(request, SURFACE_KEY, surface_object);
    xpc_release(surface_object);
    CFRelease(surface);
    dispatch_semaphore_t completion = dispatch_semaphore_create(0);
    __block int status = LIMEN_XPC_NO_REPLY;
    xpc_connection_send_message_with_reply(
        connection, request, dispatch_get_global_queue(QOS_CLASS_UTILITY, 0),
        ^(xpc_object_t reply) {
            if (reply != NULL && xpc_get_type(reply) == XPC_TYPE_DICTIONARY) {
                xpc_object_t echoed_object = xpc_dictionary_get_value(reply, SURFACE_KEY);
                IOSurfaceRef echoed = echoed_object == NULL
                    ? NULL : IOSurfaceLookupFromXPCObject(echoed_object);
                if (echoed != NULL) {
                    status = IOSurfaceGetWidth(echoed) == width &&
                                     IOSurfaceGetHeight(echoed) == height
                        ? LIMEN_XPC_OK
                        : LIMEN_XPC_BAD_REPLY;
                    CFRelease(echoed);
                } else {
                    status = LIMEN_XPC_BAD_REPLY;
                }
            }
            dispatch_semaphore_signal(completion);
        });
    if (dispatch_semaphore_wait(
            completion,
            dispatch_time(DISPATCH_TIME_NOW, PING_TIMEOUT_NANOSECONDS)) != 0) {
        status = LIMEN_XPC_TIMED_OUT;
    }
    xpc_release(request);
    xpc_connection_cancel(connection);
    xpc_release(connection);
    return status;
}

static xpc_object_t make_reply(xpc_object_t event) {
    xpc_object_t reply = xpc_dictionary_create_reply(event);
    if (reply != NULL) {
        xpc_dictionary_set_string(reply, STATUS_KEY, STATUS_READY);
    }
    return reply;
}

static void fail_reply(xpc_object_t reply) {
    if (reply != NULL) {
        xpc_dictionary_set_string(reply, STATUS_KEY, STATUS_ERROR);
    }
}

static void fail_reply_code(xpc_object_t reply, int64_t error_code) {
    fail_reply(reply);
    if (reply != NULL) {
        xpc_dictionary_set_int64(reply, ERROR_CODE_KEY, error_code);
    }
}

enum {
    EVENT_KEY = 1,
    EVENT_POINTER_MOTION = 2,
    EVENT_POINTER_BUTTON = 3,
    EVENT_POINTER_WHEEL = 4,
    EVENT_FOCUS = 5,
    EVENT_RESIZE = 6,
    EVENT_CLOSE = 7,
    EVENT_POINTER_ABSOLUTE = 8,
    EVENT_VISIBILITY = 9,
    EVENT_SLOT_RELEASED = 10,
    EVENT_CLIPBOARD = 11,
    EVENT_REFRESH = 12,
};

/* Returns the held bit for a key/button event, or NULL for untracked codes. */
static uint64_t *held_word(PresentationState *state, LimenRawEvent event, uint64_t *bit) {
    if (event.kind == EVENT_KEY && event.a >= 0 && event.a < MAX_TRACKED_KEYS) {
        *bit = 1ULL << (event.a % 64);
        return &state->held_keys[event.a / 64];
    }
    return NULL;
}

static int is_release(LimenRawEvent event) {
    return (event.kind == EVENT_KEY && event.b == 0) ||
           (event.kind == EVENT_POINTER_BUTTON && event.b == 0);
}

static int is_tracked(PresentationState *state, LimenRawEvent event) {
    uint64_t bit = 0;
    return event.kind == EVENT_POINTER_BUTTON
        ? event.a >= 0 && event.a < MAX_TRACKED_BUTTONS
        : held_word(state, event, &bit) != NULL;
}

static int is_held(PresentationState *state, LimenRawEvent event) {
    if (event.kind == EVENT_POINTER_BUTTON) {
        return (state->held_buttons & (1u << event.a)) != 0;
    }
    uint64_t bit = 0;
    uint64_t *word = held_word(state, event, &bit);
    return (*word & bit) != 0;
}

static void track_held(PresentationState *state, LimenRawEvent event) {
    if (event.kind == EVENT_POINTER_BUTTON) {
        if (event.a >= 0 && event.a < MAX_TRACKED_BUTTONS) {
            if (event.b != 0) {
                state->held_buttons |= 1u << event.a;
            } else {
                state->held_buttons &= ~(1u << event.a);
            }
        }
        return;
    }
    uint64_t bit = 0;
    uint64_t *word = held_word(state, event, &bit);
    if (word == NULL) {
        return;
    }
    if (event.b == 1) {
        *word |= bit;
    } else if (event.b == 0) {
        *word &= ~bit;
    }
}

static int enqueue_event_locked(PresentationState *state, LimenRawEvent event) {
    if (event.kind == EVENT_CLOSE) {
        state->close_requested = 1;
        return 1;
    }
    /* Only releases of tracked codes are reliable: the held bitmap bounds how
       many can wait. Untracked codes are ordinary input. */
    int release = is_release(event) && is_tracked(state, event);
    if (release && !is_held(state, event)) {
        /* Its press was never queued (for example, rejected while the guest
           stalled), so the guest has nothing to release. Accept it: Home's
           held state is already consistent with the guest's. */
        return 1;
    }
    LimenRawEvent *last = state->event_count > 0
        ? &state->events[(state->event_head + state->event_count - 1) % MAX_EVENTS]
        : NULL;
    /* Absolute motion replaces only an adjacent motion sample. Never cross a
       button/key boundary: the click must see the position that preceded it. */
    if (last != NULL && event.kind == EVENT_POINTER_ABSOLUTE &&
        last->kind == EVENT_POINTER_ABSOLUTE) {
        *last = event;
        return 1;
    }
    /* Only the latest adjacent size, refresh rate, clipboard direction, focus
       or visibility matters. Never coalesce across an input/control boundary. */
    if (last != NULL && last->kind == event.kind &&
        (event.kind == EVENT_RESIZE || event.kind == EVENT_CLIPBOARD ||
         event.kind == EVENT_REFRESH || event.kind == EVENT_FOCUS ||
         event.kind == EVENT_VISIBILITY)) {
        *last = event;
        return 1;
    }
    if (last != NULL && last->kind == event.kind &&
        (event.kind == EVENT_POINTER_MOTION || event.kind == EVENT_POINTER_WHEEL)) {
        int64_t first = (int64_t)last->a + event.a;
        int64_t second = (int64_t)last->b + event.b;
        last->a = (int32_t)(first > INT32_MAX ? INT32_MAX : first < INT32_MIN ? INT32_MIN : first);
        last->b = (int32_t)(second > INT32_MAX ? INT32_MAX : second < INT32_MIN ? INT32_MIN : second);
        return 1;
    }
    int reliable = release || event.kind == EVENT_FOCUS || event.kind == EVENT_VISIBILITY;
    size_t limit = reliable ? MAX_EVENTS : MAX_EVENTS - RELIABLE_EVENT_RESERVE;
    if (state->event_count >= limit) {
        return 0;
    }
    size_t tail = (state->event_head + state->event_count) % MAX_EVENTS;
    state->events[tail] = event;
    state->event_count++;
    track_held(state, event);
    return 1;
}

/* Slot releases first (producer state), then a pending close, then input in
   arrival order. Returns 0 when nothing is waiting. */
static int dequeue_event_locked(PresentationState *state, LimenRawEvent *event) {
    memset(event, 0, sizeof(*event));
    for (size_t slot = 0; slot < state->slot_count; ++slot) {
        uint32_t bit = (uint32_t)(1u << slot);
        if ((state->released_slots & bit) != 0) {
            state->released_slots &= ~bit;
            event->kind = EVENT_SLOT_RELEASED;
            event->a = (int32_t)slot;
            return 1;
        }
    }
    if (state->close_requested) {
        state->close_requested = 0;
        event->kind = EVENT_CLOSE;
        return 1;
    }
    if (state->event_count == 0) {
        return 0;
    }
    *event = state->events[state->event_head];
    state->event_head = (state->event_head + 1) % MAX_EVENTS;
    state->event_count--;
    return 1;
}

/* Exercise the same queue transitions as the broker, with a real pipe and
   separate reader. In particular, consuming one of two events must leave the
   reader awake, and closing the session must wake an idle reader. */
int limen_xpc_test_event_wake(void) {
    EventWake wake = {.reader = -1, .writer = -1};
    PresentationState state = {0};
    if (open_event_wake(&wake) < 0) return 1;
    struct pollfd source = {.fd = dup(wake.reader), .events = POLLIN};
    if (source.fd < 0) {
        close_event_wake(&wake);
        return 2;
    }
    int failures = 0;
    failures += poll(&source, 1, 0) != 0;
    enqueue_event_locked(&state, (LimenRawEvent){.kind = EVENT_KEY, .a = 17, .b = 1});
    sync_event_wake_locked(&wake, &state);
    failures += poll(&source, 1, 0) != 1 || !(source.revents & POLLIN);
    enqueue_event_locked(&state, (LimenRawEvent){.kind = EVENT_KEY, .a = 17, .b = 0});
    sync_event_wake_locked(&wake, &state);
    LimenRawEvent event;
    failures += !dequeue_event_locked(&state, &event) || event.b != 1;
    sync_event_wake_locked(&wake, &state);
    failures += poll(&source, 1, 0) != 1 || !(source.revents & POLLIN);
    failures += !dequeue_event_locked(&state, &event) || event.b != 0;
    sync_event_wake_locked(&wake, &state);
    failures += poll(&source, 1, 0) != 0;
    state.close_requested = 1;
    sync_event_wake_locked(&wake, &state);
    failures += limen_xpc_event_wake_wait(source.fd) != 0;
    close_event_wake(&wake);
    failures += poll(&source, 1, 0) != 1 || !(source.revents & POLLHUP);
    failures += limen_xpc_event_wake_wait(source.fd) != -1;
    close(source.fd);
    return failures;
}

// Native unit-test seam for the broker's bounded event queue: no service,
// session or global state. Each input event's acceptance is written to
// `accepted`; the queue is then drained into `drained`.
int limen_xpc_test_event_queue(const LimenRawEvent *events, size_t count,
                               int32_t *accepted, LimenRawEvent *drained,
                               size_t capacity, size_t *drained_count) {
    if ((count > 0 && (events == NULL || accepted == NULL)) || drained_count == NULL ||
        (capacity > 0 && drained == NULL)) {
        return LIMEN_XPC_INVALID_ARGUMENT;
    }
    PresentationState *state = calloc(1, sizeof(*state));
    if (state == NULL) {
        return LIMEN_XPC_INVALID_ARGUMENT;
    }
    for (size_t index = 0; index < count; ++index) {
        accepted[index] = enqueue_event_locked(state, events[index]);
    }
    size_t drained_events = 0;
    LimenRawEvent next;
    while (drained_events < capacity && dequeue_event_locked(state, &next)) {
        drained[drained_events++] = next;
    }
    *drained_count = drained_events;
    free(state);
    return LIMEN_XPC_OK;
}

static void receive_request(xpc_connection_t connection, xpc_object_t event) {
    if (xpc_get_type(event) != XPC_TYPE_DICTIONARY ||
        xpc_dictionary_get_string(event, OPERATION_KEY) == NULL) {
        return;
    }
    const char *operation = xpc_dictionary_get_string(event, OPERATION_KEY);
    xpc_object_t reply = make_reply(event);
    int one_way_event = reply == NULL && strcmp(operation, OPERATION_SEND_EVENT) == 0;
    if (reply == NULL && !one_way_event) {
        return;
    }

    if (strcmp(operation, OPERATION_PING) == 0) {
        xpc_dictionary_set_int64(reply, PID_KEY, (int64_t)getpid());
    } else if (strcmp(operation, OPERATION_SURFACE_ECHO) == 0) {
        xpc_object_t object = xpc_dictionary_get_value(event, SURFACE_KEY);
        IOSurfaceRef surface = object == NULL ? NULL : IOSurfaceLookupFromXPCObject(object);
        if (surface == NULL) {
            fail_reply(reply);
        } else {
            xpc_object_t echoed = IOSurfaceCreateXPCObject(surface);
            CFRelease(surface);
            if (echoed == NULL) {
                fail_reply(reply);
            } else {
                xpc_dictionary_set_value(reply, SURFACE_KEY, echoed);
                xpc_release(echoed);
            }
        }
    } else if (strcmp(operation, OPERATION_REGISTER) == 0) {
        const char *session = xpc_dictionary_get_string(event, SESSION_KEY);
        uint64_t width = xpc_dictionary_get_uint64(event, WIDTH_KEY);
        uint64_t height = xpc_dictionary_get_uint64(event, HEIGHT_KEY);
        uint64_t count = xpc_dictionary_get_uint64(event, COUNT_KEY);
        IOSurfaceRef imported[MAX_SLOTS] = {NULL};
        int valid = valid_name(session, MAX_SESSION) && width > 0 && height > 0 &&
                    width <= UINT32_MAX && height <= UINT32_MAX &&
                    count >= MIN_SLOTS && count <= MAX_SLOTS;
        for (size_t index = 0; valid && index < count; ++index) {
            char key[32];
            surface_key(key, sizeof(key), index);
            xpc_object_t object = xpc_dictionary_get_value(event, key);
            imported[index] = object == NULL ? NULL : IOSurfaceLookupFromXPCObject(object);
            valid = imported[index] != NULL &&
                    IOSurfaceGetWidth(imported[index]) == width &&
                    IOSurfaceGetHeight(imported[index]) == height;
        }
        if (!valid) {
            for (size_t index = 0; index < MAX_SLOTS; ++index) {
                if (imported[index] != NULL) CFRelease(imported[index]);
            }
            fail_reply(reply);
        } else {
            pthread_mutex_lock(&presentation_lock);
            clear_presentation_locked();
            presentation.registered = 1;
            snprintf(presentation.session, sizeof(presentation.session), "%s", session);
            presentation.width = (uint32_t)width;
            presentation.height = (uint32_t)height;
            presentation.slot_count = (size_t)count;
            presentation.next_order = 1;
            for (size_t index = 0; index < presentation.slot_count; ++index) {
                presentation.slots[index].surface = imported[index];
                presentation.slots[index].frame.slot = (uint32_t)index;
            }
            pthread_mutex_unlock(&presentation_lock);
        }
    } else if (strcmp(operation, OPERATION_OPEN_EVENT_WAKE) == 0) {
        const char *session = xpc_dictionary_get_string(event, SESSION_KEY);
        pthread_mutex_lock(&presentation_lock);
        if (!session_matches_locked(session) || event_wake.writer >= 0 ||
            open_event_wake(&event_wake) < 0) {
            fail_reply(reply);
        } else {
            xpc_dictionary_set_fd(reply, EVENT_WAKE_FD_KEY, event_wake.reader);
            sync_event_wake_locked(&event_wake, &presentation);
        }
        pthread_mutex_unlock(&presentation_lock);
    } else if (strcmp(operation, OPERATION_ACQUIRE_SURFACE) == 0) {
        const char *session = xpc_dictionary_get_string(event, SESSION_KEY);
        uint64_t slot = xpc_dictionary_get_uint64(event, SLOT_KEY);
        pthread_mutex_lock(&presentation_lock);
        if (!presentation.registered) {
            fail_reply_code(reply, LIMEN_XPC_SESSION_NOT_REGISTERED);
        } else if (!valid_name(session, MAX_SESSION) ||
                   strcmp(session, presentation.session) != 0) {
            fail_reply_code(reply, LIMEN_XPC_SESSION_MISMATCH);
        } else if (slot >= presentation.slot_count) {
            fail_reply_code(reply, LIMEN_XPC_SLOT_OUT_OF_RANGE);
        } else {
            xpc_object_t object =
                IOSurfaceCreateXPCObject(presentation.slots[slot].surface);
            if (object == NULL) {
                fail_reply_code(reply, LIMEN_XPC_SURFACE_EXPORT_FAILED);
            } else {
                xpc_dictionary_set_value(reply, SURFACE_KEY, object);
                xpc_release(object);
            }
        }
        pthread_mutex_unlock(&presentation_lock);
    } else if (strcmp(operation, OPERATION_SLOT_AVAILABLE) == 0) {
        const char *session = xpc_dictionary_get_string(event, SESSION_KEY);
        uint64_t slot = xpc_dictionary_get_uint64(event, SLOT_KEY);
        pthread_mutex_lock(&presentation_lock);
        if (!session_matches_locked(session) || slot >= presentation.slot_count) {
            fail_reply(reply);
        } else {
            xpc_dictionary_set_bool(
                reply, AVAILABLE_KEY, !presentation.slots[slot].pending);
        }
        pthread_mutex_unlock(&presentation_lock);
    } else if (strcmp(operation, OPERATION_FRAME_READY) == 0) {
        const char *session = xpc_dictionary_get_string(event, SESSION_KEY);
        const char *configuration = xpc_dictionary_get_string(event, CONFIGURATION_KEY);
        uint64_t slot = xpc_dictionary_get_uint64(event, SLOT_KEY);
        uint64_t generation = xpc_dictionary_get_uint64(event, GENERATION_KEY);
        uint64_t width = xpc_dictionary_get_uint64(event, WIDTH_KEY);
        uint64_t height = xpc_dictionary_get_uint64(event, HEIGHT_KEY);
        uint64_t sx = xpc_dictionary_get_uint64(event, SOURCE_X_KEY);
        uint64_t sy = xpc_dictionary_get_uint64(event, SOURCE_Y_KEY);
        uint64_t sw = xpc_dictionary_get_uint64(event, SOURCE_WIDTH_KEY);
        uint64_t sh = xpc_dictionary_get_uint64(event, SOURCE_HEIGHT_KEY);
        pthread_mutex_lock(&presentation_lock);
        int valid = session_matches_locked(session) && valid_name(configuration, MAX_CONFIGURATION) &&
                    slot < presentation.slot_count && generation > 0 &&
                    width == presentation.width && height == presentation.height &&
                    sw > 0 && sh > 0 && sx + sw <= width && sy + sh <= height;
        PresentationSlot *target = valid ? &presentation.slots[slot] : NULL;
        if (!valid || target->pending || generation <= target->last_consumed_generation) {
            fail_reply(reply);
        } else {
            target->pending = 1;
            target->delivered = 0;
            target->generation = generation;
            target->order = presentation.next_order++;
            snprintf(target->configuration, sizeof(target->configuration), "%s", configuration);
            target->frame.slot = (uint32_t)slot;
            target->frame.generation = generation;
            target->frame.width = (uint32_t)width;
            target->frame.height = (uint32_t)height;
            target->frame.source_x = (uint32_t)sx;
            target->frame.source_y = (uint32_t)sy;
            target->frame.source_width = (uint32_t)sw;
            target->frame.source_height = (uint32_t)sh;
        }
        pthread_mutex_unlock(&presentation_lock);
    } else if (strcmp(operation, OPERATION_POLL_HOME) == 0) {
        const char *session = xpc_dictionary_get_string(event, SESSION_KEY);
        pthread_mutex_lock(&presentation_lock);
        if (!session_matches_locked(session)) {
            fail_reply(reply);
        } else {
            xpc_dictionary_set_bool(reply, CLEARED_KEY, presentation.cleared);
            presentation.cleared = 0;
            PresentationSlot *selected = NULL;
            for (size_t index = 0; index < presentation.slot_count; ++index) {
                PresentationSlot *candidate = &presentation.slots[index];
                if (candidate->pending && !candidate->delivered &&
                    (selected == NULL || candidate->order < selected->order)) {
                    selected = candidate;
                }
            }
            xpc_dictionary_set_bool(reply, HAS_FRAME_KEY, selected != NULL);
            if (selected != NULL) {
                selected->delivered = 1;
                LimenRawFrame *frame = &selected->frame;
                xpc_dictionary_set_uint64(reply, SLOT_KEY, frame->slot);
                xpc_dictionary_set_uint64(reply, GENERATION_KEY, frame->generation);
                xpc_dictionary_set_uint64(reply, WIDTH_KEY, frame->width);
                xpc_dictionary_set_uint64(reply, HEIGHT_KEY, frame->height);
                xpc_dictionary_set_uint64(reply, SOURCE_X_KEY, frame->source_x);
                xpc_dictionary_set_uint64(reply, SOURCE_Y_KEY, frame->source_y);
                xpc_dictionary_set_uint64(reply, SOURCE_WIDTH_KEY, frame->source_width);
                xpc_dictionary_set_uint64(reply, SOURCE_HEIGHT_KEY, frame->source_height);
                xpc_dictionary_set_string(reply, CONFIGURATION_KEY, selected->configuration);
            }
            xpc_dictionary_set_bool(reply, HAS_CURSOR_KEY, presentation.cursor_dirty);
            if (presentation.cursor_dirty) {
                LimenRawCursor *cursor = &presentation.cursor;
                xpc_dictionary_set_uint64(reply, KIND_KEY, cursor->kind);
                /* Frame and cursor share width/height keys, but Home consumes
                   both from one reply. Store cursor dimensions under the cursor
                   keys already used for hotspot/position plus dedicated data. */
                xpc_dictionary_set_uint64(reply, CURSOR_WIDTH_KEY, cursor->width);
                xpc_dictionary_set_uint64(reply, CURSOR_HEIGHT_KEY, cursor->height);
                xpc_dictionary_set_uint64(reply, HOT_X_KEY, cursor->hot_x);
                xpc_dictionary_set_uint64(reply, HOT_Y_KEY, cursor->hot_y);
                xpc_dictionary_set_uint64(reply, X_KEY, cursor->x);
                xpc_dictionary_set_uint64(reply, Y_KEY, cursor->y);
                if (cursor->kind == 1) {
                    xpc_dictionary_set_data(
                        reply, PIXELS_KEY, presentation.cursor_pixels,
                        presentation.cursor_pixel_bytes);
                }
                presentation.cursor_dirty = 0;
                if (cursor->kind == 3) {
                    memset(cursor, 0, sizeof(*cursor));
                    presentation.cursor_pixel_bytes = 0;
                }
            }
        }
        pthread_mutex_unlock(&presentation_lock);
    } else if (strcmp(operation, OPERATION_POLL_FRAME) == 0) {
        const char *session = xpc_dictionary_get_string(event, SESSION_KEY);
        pthread_mutex_lock(&presentation_lock);
        if (!session_matches_locked(session)) {
            fail_reply(reply);
        } else {
            PresentationSlot *selected = NULL;
            for (size_t index = 0; index < presentation.slot_count; ++index) {
                PresentationSlot *candidate = &presentation.slots[index];
                if (candidate->pending && !candidate->delivered &&
                    (selected == NULL || candidate->order < selected->order)) {
                    selected = candidate;
                }
            }
            xpc_dictionary_set_bool(reply, HAS_KEY, selected != NULL);
            if (selected != NULL) {
                selected->delivered = 1;
                LimenRawFrame *frame = &selected->frame;
                xpc_dictionary_set_uint64(reply, SLOT_KEY, frame->slot);
                xpc_dictionary_set_uint64(reply, GENERATION_KEY, frame->generation);
                xpc_dictionary_set_uint64(reply, WIDTH_KEY, frame->width);
                xpc_dictionary_set_uint64(reply, HEIGHT_KEY, frame->height);
                xpc_dictionary_set_uint64(reply, SOURCE_X_KEY, frame->source_x);
                xpc_dictionary_set_uint64(reply, SOURCE_Y_KEY, frame->source_y);
                xpc_dictionary_set_uint64(reply, SOURCE_WIDTH_KEY, frame->source_width);
                xpc_dictionary_set_uint64(reply, SOURCE_HEIGHT_KEY, frame->source_height);
                xpc_dictionary_set_string(reply, CONFIGURATION_KEY, selected->configuration);
            }
        }
        pthread_mutex_unlock(&presentation_lock);
    } else if (strcmp(operation, OPERATION_FRAME_CONSUMED) == 0) {
        const char *session = xpc_dictionary_get_string(event, SESSION_KEY);
        uint64_t slot = xpc_dictionary_get_uint64(event, SLOT_KEY);
        uint64_t generation = xpc_dictionary_get_uint64(event, GENERATION_KEY);
        pthread_mutex_lock(&presentation_lock);
        if (!session_matches_locked(session) || slot >= presentation.slot_count ||
            !presentation.slots[slot].pending ||
            presentation.slots[slot].generation != generation) {
            fail_reply(reply);
        } else {
            PresentationSlot *target = &presentation.slots[slot];
            target->pending = 0;
            target->delivered = 0;
            target->last_consumed_generation = generation;
            /* Slot reuse is producer state, not user input. Keep it in a
               three-bit mask so pointer/key bursts can never crowd out a
               release notification and a release can never fill the bounded
               input queue. */
            presentation.released_slots |= (uint32_t)(1u << slot);
            sync_event_wake_locked(&event_wake, &presentation);
        }
        pthread_mutex_unlock(&presentation_lock);
    } else if (strcmp(operation, OPERATION_SEND_EVENT) == 0) {
        const char *session = xpc_dictionary_get_string(event, SESSION_KEY);
        LimenRawEvent queued = {
            .kind = (uint32_t)xpc_dictionary_get_uint64(event, KIND_KEY),
            .a = (int32_t)xpc_dictionary_get_int64(event, A_KEY),
            .b = (int32_t)xpc_dictionary_get_int64(event, B_KEY),
            .c = (int32_t)xpc_dictionary_get_int64(event, C_KEY),
        };
        pthread_mutex_lock(&presentation_lock);
        if (!session_matches_locked(session) || queued.kind < 1 ||
            (queued.kind > 9 && queued.kind != 11 && queued.kind != 12) ||
            (queued.kind == 8 && (queued.a < 0 || queued.a > 32767 ||
                                 queued.b < 0 || queued.b > 32767)) ||
            (queued.kind == 11 && (queued.a < 0 || queued.a > 3 ||
                                   queued.b != 0 || queued.c != 0)) ||
            (queued.kind == 12 && ((queued.a != 30 && queued.a != 60 && queued.a != 120) ||
                                   queued.b != 0 || queued.c != 0)) ||
            !enqueue_event_locked(&presentation, queued)) {
            fail_reply(reply);
        } else {
            sync_event_wake_locked(&event_wake, &presentation);
        }
        pthread_mutex_unlock(&presentation_lock);
    } else if (strcmp(operation, OPERATION_POLL_VMM_EVENT) == 0) {
        const char *session = xpc_dictionary_get_string(event, SESSION_KEY);
        pthread_mutex_lock(&presentation_lock);
        if (!session_matches_locked(session)) {
            fail_reply(reply);
        } else {
            LimenRawEvent queued;
            int has = dequeue_event_locked(&presentation, &queued);
            sync_event_wake_locked(&event_wake, &presentation);
            xpc_dictionary_set_bool(reply, HAS_KEY, has);
            if (has) {
                xpc_dictionary_set_uint64(reply, KIND_KEY, queued.kind);
                xpc_dictionary_set_int64(reply, A_KEY, queued.a);
                xpc_dictionary_set_int64(reply, B_KEY, queued.b);
                xpc_dictionary_set_int64(reply, C_KEY, queued.c);
            }
        }
        pthread_mutex_unlock(&presentation_lock);
    } else if (strcmp(operation, OPERATION_CURSOR_UPDATE) == 0) {
        const char *session = xpc_dictionary_get_string(event, SESSION_KEY);
        uint64_t width = xpc_dictionary_get_uint64(event, WIDTH_KEY);
        uint64_t height = xpc_dictionary_get_uint64(event, HEIGHT_KEY);
        uint64_t hot_x = xpc_dictionary_get_uint64(event, HOT_X_KEY);
        uint64_t hot_y = xpc_dictionary_get_uint64(event, HOT_Y_KEY);
        size_t length = 0;
        const void *pixels = xpc_dictionary_get_data(event, PIXELS_KEY, &length);
        size_t expected = (size_t)width * (size_t)height * 4;
        pthread_mutex_lock(&presentation_lock);
        if (!session_matches_locked(session) || width == 0 || height == 0 ||
            width > MAX_CURSOR_EDGE || height > MAX_CURSOR_EDGE ||
            hot_x >= width || hot_y >= height || pixels == NULL ||
            length != expected || length > MAX_CURSOR_BYTES) {
            fail_reply(reply);
        } else {
            presentation.cursor.kind = 1;
            presentation.cursor.width = (uint32_t)width;
            presentation.cursor.height = (uint32_t)height;
            presentation.cursor.hot_x = (uint32_t)hot_x;
            presentation.cursor.hot_y = (uint32_t)hot_y;
            presentation.cursor.x = (uint32_t)xpc_dictionary_get_uint64(event, X_KEY);
            presentation.cursor.y = (uint32_t)xpc_dictionary_get_uint64(event, Y_KEY);
            presentation.cursor.pixel_bytes = (uint32_t)length;
            memcpy(presentation.cursor_pixels, pixels, length);
            presentation.cursor_pixel_bytes = length;
            presentation.cursor_dirty = 1;
        }
        pthread_mutex_unlock(&presentation_lock);
    } else if (strcmp(operation, OPERATION_CURSOR_MOVE) == 0) {
        const char *session = xpc_dictionary_get_string(event, SESSION_KEY);
        pthread_mutex_lock(&presentation_lock);
        if (!session_matches_locked(session)) {
            fail_reply(reply);
        } else {
            presentation.cursor.x = (uint32_t)xpc_dictionary_get_uint64(event, X_KEY);
            presentation.cursor.y = (uint32_t)xpc_dictionary_get_uint64(event, Y_KEY);
            presentation.cursor.hot_x = (uint32_t)xpc_dictionary_get_uint64(event, HOT_X_KEY);
            presentation.cursor.hot_y = (uint32_t)xpc_dictionary_get_uint64(event, HOT_Y_KEY);
            if (presentation.cursor.kind != 1 || !presentation.cursor_dirty) {
                presentation.cursor.kind = 2;
            }
            presentation.cursor_dirty = 1;
        }
        pthread_mutex_unlock(&presentation_lock);
    } else if (strcmp(operation, OPERATION_CURSOR_CLEAR) == 0) {
        const char *session = xpc_dictionary_get_string(event, SESSION_KEY);
        pthread_mutex_lock(&presentation_lock);
        if (!session_matches_locked(session)) {
            fail_reply(reply);
        } else {
            presentation.cursor.kind = 3;
            presentation.cursor_dirty = 1;
        }
        pthread_mutex_unlock(&presentation_lock);
    } else if (strcmp(operation, OPERATION_POLL_CURSOR) == 0) {
        const char *session = xpc_dictionary_get_string(event, SESSION_KEY);
        pthread_mutex_lock(&presentation_lock);
        if (!session_matches_locked(session)) {
            fail_reply(reply);
        } else {
            xpc_dictionary_set_bool(reply, HAS_KEY, presentation.cursor_dirty);
            if (presentation.cursor_dirty) {
                LimenRawCursor *cursor = &presentation.cursor;
                xpc_dictionary_set_uint64(reply, KIND_KEY, cursor->kind);
                xpc_dictionary_set_uint64(reply, WIDTH_KEY, cursor->width);
                xpc_dictionary_set_uint64(reply, HEIGHT_KEY, cursor->height);
                xpc_dictionary_set_uint64(reply, HOT_X_KEY, cursor->hot_x);
                xpc_dictionary_set_uint64(reply, HOT_Y_KEY, cursor->hot_y);
                xpc_dictionary_set_uint64(reply, X_KEY, cursor->x);
                xpc_dictionary_set_uint64(reply, Y_KEY, cursor->y);
                if (cursor->kind == 1) {
                    xpc_dictionary_set_data(
                        reply, PIXELS_KEY, presentation.cursor_pixels,
                        presentation.cursor_pixel_bytes);
                }
                presentation.cursor_dirty = 0;
                if (cursor->kind == 3) {
                    memset(cursor, 0, sizeof(*cursor));
                    presentation.cursor_pixel_bytes = 0;
                }
            }
        }
        pthread_mutex_unlock(&presentation_lock);
    } else if (strcmp(operation, OPERATION_CLEAR) == 0) {
        const char *session = xpc_dictionary_get_string(event, SESSION_KEY);
        pthread_mutex_lock(&presentation_lock);
        if (!session_matches_locked(session)) {
            fail_reply(reply);
        } else {
            // Delivered slots may still have Home GPU reads pending.
            invalidate_unpublished_frames(&presentation);
            sync_event_wake_locked(&event_wake, &presentation);
        }
        pthread_mutex_unlock(&presentation_lock);
    } else if (strcmp(operation, OPERATION_UNREGISTER) == 0) {
        const char *session = xpc_dictionary_get_string(event, SESSION_KEY);
        pthread_mutex_lock(&presentation_lock);
        if (!session_matches_locked(session)) {
            fail_reply(reply);
        } else {
            clear_presentation_locked();
        }
        pthread_mutex_unlock(&presentation_lock);
    } else {
        fail_reply(reply);
    }

    if (reply != NULL) {
        xpc_connection_send_message(connection, reply);
        xpc_release(reply);
    }
}

static void accept_connection(xpc_connection_t connection) {
    xpc_connection_set_event_handler(connection, ^(xpc_object_t event) {
        receive_request(connection, event);
    });
    xpc_connection_resume(connection);
}

static void service_main_handler(xpc_connection_t connection) {
    accept_connection(connection);
}

int limen_xpc_service_main(void) {
    xpc_main(service_main_handler);
    return 0;
}
