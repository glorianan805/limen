#include <IOSurface/IOSurface.h>
#include <mach/mach.h>
#include <mach/mach_param.h>
#include <mach/mach_time.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/fileport.h>

// Limen's per-launch parent/child rendezvous. The parent temporarily places
// send rights in otherwise-unused registered-port slots while spawning the
// VMM, then immediately restores its original registered-port table. There is
// no global service name or IOSurface ID.

enum {
    LIMEN_RELAY_OK = 0,
    LIMEN_RELAY_INVALID_ARGUMENT = 1,
    LIMEN_RELAY_MACH_FAILURE = 2,
    LIMEN_RELAY_TOO_LARGE = 3,
    LIMEN_RELAY_STOPPED = 4,
    LIMEN_RELAY_NO_FREE_SLOT = 5,
    LIMEN_RELAY_UNRESPONSIVE = 6,
};

enum {
    RELAY_MESSAGE_ID = 0x4153524c, // 'ASRL'
    RELAY_STOP_ID = 0x41535354,    // 'ASST'
    RELAY_MAX_PAYLOAD = 256 * 1024,
    RELAY_TIMEOUT_MS = 5000,
    RELAY_STALL_LIMIT_MS = 60000,
    RELAY_PEER_CHECK_MS = 250,
};

typedef struct {
    mach_port_t receive_port;
} RelayServer;

typedef struct {
    mach_port_t server_port;
    uint32_t timeout_ms;
    uint32_t stall_limit_ms;
} RelayClient;

static void configure_client(RelayClient *client, mach_port_t port) {
    client->server_port = port;
    client->timeout_ms = RELAY_TIMEOUT_MS;
    client->stall_limit_ms = RELAY_STALL_LIMIT_MS;
}

static uint64_t monotonic_ms(void) {
    mach_timebase_info_data_t timebase;
    (void)mach_timebase_info(&timebase);
    return (uint64_t)(((__uint128_t)mach_absolute_time() * timebase.numer) /
                      timebase.denom / 1000000);
}

static int peer_dead(RelayClient *client) {
    mach_port_type_t type = 0;
    return mach_port_type(mach_task_self(), client->server_port, &type) != KERN_SUCCESS ||
           (type & MACH_PORT_TYPE_DEAD_NAME) != 0;
}

// Retry the unsent message, or keep receiving on the SAME reply port after
// sending. Never replay a delivered request: frame/input operations may already
// have happened. Short waits detect app port death even during a stalled RPC.
static mach_msg_return_t wait_for_peer(
    RelayClient *client, mach_msg_header_t *message, int sending,
    mach_msg_size_t receive_size, mach_port_t reply, uint64_t started,
    int *stalled, int *status) {
    int returned_rights = 0;
    int timed_out = 0;
    for (;;) {
        uint64_t elapsed = monotonic_ms() - started;
        if (!*stalled && elapsed >= client->timeout_ms) {
            *stalled = 1;
            fprintf(stderr, "LIMEN_PRESENT_RELAY_STALL duration_ms=%llu phase=%s\n",
                    (unsigned long long)elapsed, sending ? "send" : "receive");
        }
        // Keep the normal per-frame path free of extra Mach port queries.
        if (timed_out && peer_dead(client)) {
            if (returned_rights) mach_msg_destroy(message);
            *status = LIMEN_RELAY_STOPPED;
            return MACH_SEND_INVALID_DEST;
        }
        if (elapsed >= client->stall_limit_ms) {
            if (returned_rights) mach_msg_destroy(message);
            fprintf(stderr, "LIMEN_PRESENT_RELAY_UNRESPONSIVE duration_ms=%llu\n",
                    (unsigned long long)elapsed);
            *status = LIMEN_RELAY_UNRESPONSIVE;
            return sending ? MACH_SEND_TIMED_OUT : MACH_RCV_TIMED_OUT;
        }
        uint32_t wait = (uint32_t)(client->stall_limit_ms - elapsed);
        if (wait > RELAY_PEER_CHECK_MS) wait = RELAY_PEER_CHECK_MS;
        if (!*stalled && wait > client->timeout_ms - elapsed)
            wait = (uint32_t)(client->timeout_ms - elapsed);
        mach_msg_return_t mr = mach_msg(
            message, sending ? (MACH_SEND_MSG | MACH_SEND_TIMEOUT) :
                               (MACH_RCV_MSG | MACH_RCV_TIMEOUT),
            sending ? message->msgh_size : 0, sending ? 0 : receive_size,
            sending ? MACH_PORT_NULL : reply, wait, MACH_PORT_NULL);
        returned_rights = mr == MACH_SEND_TIMED_OUT;
        if (mr == MACH_SEND_TIMED_OUT || mr == MACH_RCV_TIMED_OUT) {
            timed_out = 1;
            continue;
        }
        if (mr == MACH_SEND_INVALID_DEST || mr == MACH_RCV_PORT_DIED ||
            (mr == MACH_MSG_SUCCESS && !sending &&
             message->msgh_id == MACH_NOTIFY_SEND_ONCE)) {
            *status = LIMEN_RELAY_STOPPED;
        } else {
            *status = mr == MACH_MSG_SUCCESS ? LIMEN_RELAY_OK : LIMEN_RELAY_MACH_FAILURE;
        }
        return mr;
    }
}

typedef struct {
    mach_port_array_t original_ports;
    mach_msg_type_number_t original_count;
    int installed;
} RelayInheritance;

typedef struct {
    mach_msg_header_t header;
    uint32_t length;
    uint8_t payload[];
} PlainMessage;

typedef struct {
    mach_msg_header_t header;
    mach_msg_body_t body;
    mach_msg_port_descriptor_t surface;
    uint32_t length;
    uint8_t payload[];
} SurfaceMessage;

// Per-thread scratch preserves concurrent coordinator/Metal callback calls.
// Receive overwrites the message bytes; only outgoing metadata needs clearing.
// No 256 KiB calloc/free per RPC; TLS is released with its thread.
typedef union {
    mach_msg_header_t alignment;
    uint8_t bytes[sizeof(SurfaceMessage) + RELAY_MAX_PAYLOAD + 512];
} RelayBuffer;
static _Thread_local RelayBuffer relay_incoming;
static _Thread_local RelayBuffer relay_outgoing;

static int valid_payload(const uint8_t *payload, size_t length) {
    return length <= RELAY_MAX_PAYLOAD && (length == 0 || payload != NULL);
}

static size_t aligned_message_size(size_t base, size_t payload) {
    return (base + payload + 3u) & ~(size_t)3u;
}

static void release_port_array(mach_port_array_t ports, mach_msg_type_number_t count) {
    if (ports == NULL) return;
    for (mach_msg_type_number_t i = 0; i < count; ++i) {
        if (ports[i] != MACH_PORT_NULL) {
            (void)mach_port_deallocate(mach_task_self(), ports[i]);
        }
    }
    (void)vm_deallocate(
        mach_task_self(), (vm_address_t)ports, (vm_size_t)(count * sizeof(mach_port_t)));
}

void *limen_mach_relay_server_create(void) {
    RelayServer *server = calloc(1, sizeof(*server));
    if (server == NULL) return NULL;
    kern_return_t kr = mach_port_allocate(
        mach_task_self(), MACH_PORT_RIGHT_RECEIVE, &server->receive_port);
    if (kr != KERN_SUCCESS) {
        free(server);
        return NULL;
    }
    kr = mach_port_insert_right(
        mach_task_self(), server->receive_port, server->receive_port,
        MACH_MSG_TYPE_MAKE_SEND);
    if (kr != KERN_SUCCESS) {
        (void)mach_port_destruct(mach_task_self(), server->receive_port, 0, 0);
        free(server);
        return NULL;
    }
    return server;
}

void limen_mach_relay_server_destroy(void *opaque) {
    RelayServer *server = (RelayServer *)opaque;
    if (server == NULL) return;
    if (server->receive_port != MACH_PORT_NULL) {
        (void)mach_port_destruct(mach_task_self(), server->receive_port, -1, 0);
    }
    free(server);
}

int limen_mach_relay_install_for_spawn(
    void *opaque, int event_reader, uint32_t *slot_out, uint32_t *event_slot_out,
    void **inheritance_out) {
    RelayServer *server = (RelayServer *)opaque;
    if (server == NULL || slot_out == NULL || event_slot_out == NULL ||
        inheritance_out == NULL) {
        return LIMEN_RELAY_INVALID_ARGUMENT;
    }
    mach_port_array_t current = NULL;
    mach_msg_type_number_t count = 0;
    kern_return_t kr = mach_ports_lookup(mach_task_self(), &current, &count);
    if (kr != KERN_SUCCESS || current == NULL || count == 0 ||
        count > TASK_PORT_REGISTER_MAX) {
        if (current != NULL) release_port_array(current, count);
        return LIMEN_RELAY_MACH_FAILURE;
    }
    uint32_t slot = UINT32_MAX;
    uint32_t event_slot = UINT32_MAX;
    for (mach_msg_type_number_t i = 0; i < count; ++i) {
        if (current[i] == MACH_PORT_NULL) {
            if (slot == UINT32_MAX) {
                slot = i;
            } else if (event_reader >= 0) {
                event_slot = i;
                break;
            }
        }
    }
    if (slot == UINT32_MAX) {
        release_port_array(current, count);
        return LIMEN_RELAY_NO_FREE_SLOT;
    }
    fileport_t event_port = FILEPORT_NULL;
    if (event_slot != UINT32_MAX && fileport_makeport(event_reader, &event_port) < 0) {
        event_slot = UINT32_MAX;
        event_port = FILEPORT_NULL;
    }

    mach_port_t replacement[TASK_PORT_REGISTER_MAX] = {MACH_PORT_NULL};
    for (mach_msg_type_number_t i = 0; i < count; ++i) {
        replacement[i] = current[i];
    }
    replacement[slot] = server->receive_port;
    if (event_port != FILEPORT_NULL) replacement[event_slot] = event_port;
    kr = mach_ports_register(mach_task_self(), replacement, count);
    if (event_port != FILEPORT_NULL) {
        (void)mach_port_deallocate(mach_task_self(), event_port);
    }
    if (kr != KERN_SUCCESS) {
        release_port_array(current, count);
        return LIMEN_RELAY_MACH_FAILURE;
    }

    RelayInheritance *inheritance = calloc(1, sizeof(*inheritance));
    if (inheritance == NULL) {
        (void)mach_ports_register(mach_task_self(), current, count);
        release_port_array(current, count);
        return LIMEN_RELAY_MACH_FAILURE;
    }
    inheritance->original_ports = current;
    inheritance->original_count = count;
    inheritance->installed = 1;
    *slot_out = slot;
    *event_slot_out = event_slot;
    *inheritance_out = inheritance;
    return LIMEN_RELAY_OK;
}

int limen_mach_relay_event_wake_connect(uint32_t slot) {
    mach_port_array_t ports = NULL;
    mach_msg_type_number_t count = 0;
    kern_return_t kr = mach_ports_lookup(mach_task_self(), &ports, &count);
    if (kr != KERN_SUCCESS || ports == NULL || slot >= count ||
        ports[slot] == MACH_PORT_NULL) {
        if (ports != NULL) release_port_array(ports, count);
        return -1;
    }
    fileport_t event_port = ports[slot];
    ports[slot] = MACH_PORT_NULL;
    kr = mach_ports_register(mach_task_self(), ports, count);
    int reader = kr == KERN_SUCCESS ? fileport_makefd(event_port) : -1;
    (void)mach_port_deallocate(mach_task_self(), event_port);
    release_port_array(ports, count);
    return reader;
}

int limen_mach_relay_restore_after_spawn(void *opaque) {
    RelayInheritance *inheritance = (RelayInheritance *)opaque;
    if (inheritance == NULL) return LIMEN_RELAY_INVALID_ARGUMENT;
    int status = LIMEN_RELAY_OK;
    if (inheritance->installed) {
        kern_return_t kr = mach_ports_register(
            mach_task_self(), inheritance->original_ports, inheritance->original_count);
        if (kr != KERN_SUCCESS) status = LIMEN_RELAY_MACH_FAILURE;
        inheritance->installed = 0;
    }
    release_port_array(inheritance->original_ports, inheritance->original_count);
    free(inheritance);
    return status;
}

void *limen_mach_relay_client_connect(uint32_t slot) {
    mach_port_array_t ports = NULL;
    mach_msg_type_number_t count = 0;
    kern_return_t kr = mach_ports_lookup(mach_task_self(), &ports, &count);
    if (kr != KERN_SUCCESS || ports == NULL || slot >= count ||
        ports[slot] == MACH_PORT_NULL) {
        if (ports != NULL) release_port_array(ports, count);
        return NULL;
    }
    RelayClient *client = calloc(1, sizeof(*client));
    if (client == NULL) {
        release_port_array(ports, count);
        return NULL;
    }
    configure_client(client, ports[slot]);
    ports[slot] = MACH_PORT_NULL; // transfer this lookup reference to RelayClient.
    release_port_array(ports, count);
    return client;
}

void limen_mach_relay_client_disconnect(void *opaque) {
    RelayClient *client = (RelayClient *)opaque;
    if (client == NULL) return;
    if (client->server_port != MACH_PORT_NULL) {
        (void)mach_port_deallocate(mach_task_self(), client->server_port);
    }
    free(client);
}

// Native unit-test connection: no registered-port or process environment edits.
void *limen_mach_relay_test_connect(void *opaque) {
    RelayServer *server = (RelayServer *)opaque;
    if (server == NULL) return NULL;
    RelayClient *client = calloc(1, sizeof(*client));
    if (client == NULL) return NULL;
    if (mach_port_mod_refs(mach_task_self(), server->receive_port,
                          MACH_PORT_RIGHT_SEND, 1) != KERN_SUCCESS) {
        free(client);
        return NULL;
    }
    configure_client(client, server->receive_port);
    return client;
}

// Per-client shortened deadlines for fake-server tests; production is fixed.
void limen_mach_relay_test_deadlines(void *opaque, uint32_t timeout, uint32_t limit) {
    RelayClient *client = (RelayClient *)opaque;
    client->timeout_ms = timeout;
    client->stall_limit_ms = limit;
}

void limen_mach_relay_test_drop_reply(uint32_t port) {
    (void)mach_port_deallocate(mach_task_self(), port);
}

int limen_mach_relay_test_fill_queue(void *opaque) {
    RelayServer *server = (RelayServer *)opaque;
    int count = 0;
    for (;;) {
        mach_msg_header_t header = {0};
        header.msgh_bits = MACH_MSGH_BITS(MACH_MSG_TYPE_COPY_SEND, 0);
        header.msgh_size = sizeof(header);
        header.msgh_remote_port = server->receive_port;
        header.msgh_id = RELAY_STOP_ID;
        mach_msg_return_t mr = mach_msg(
            &header, MACH_SEND_MSG | MACH_SEND_TIMEOUT, header.msgh_size, 0,
            MACH_PORT_NULL, 0, MACH_PORT_NULL);
        if (mr == MACH_SEND_TIMED_OUT) {
            mach_msg_destroy(&header);
            return count;
        }
        if (mr != MACH_MSG_SUCCESS) return -1;
        ++count;
    }
}

int limen_mach_relay_server_wake(void *opaque) {
    RelayServer *server = (RelayServer *)opaque;
    if (server == NULL) return LIMEN_RELAY_INVALID_ARGUMENT;
    mach_msg_header_t header = {0};
    header.msgh_bits = MACH_MSGH_BITS(MACH_MSG_TYPE_COPY_SEND, 0);
    header.msgh_size = (mach_msg_size_t)sizeof(header);
    header.msgh_remote_port = server->receive_port;
    header.msgh_id = RELAY_STOP_ID;
    mach_msg_return_t mr = mach_msg(
        &header, MACH_SEND_MSG | MACH_SEND_TIMEOUT, header.msgh_size, 0,
        MACH_PORT_NULL, RELAY_TIMEOUT_MS, MACH_PORT_NULL);
    return mr == MACH_MSG_SUCCESS ? LIMEN_RELAY_OK : LIMEN_RELAY_MACH_FAILURE;
}

int limen_mach_relay_receive(
    void *opaque, uint8_t *payload, size_t capacity, size_t *length_out,
    uint32_t *reply_port_out) {
    RelayServer *server = (RelayServer *)opaque;
    if (server == NULL || payload == NULL || length_out == NULL ||
        reply_port_out == NULL || capacity == 0) {
        return LIMEN_RELAY_INVALID_ARGUMENT;
    }
    size_t allocation = sizeof(relay_incoming);
    PlainMessage *message = (PlainMessage *)relay_incoming.bytes;
    mach_msg_return_t mr = mach_msg(
        &message->header, MACH_RCV_MSG, 0, (mach_msg_size_t)allocation,
        server->receive_port, MACH_MSG_TIMEOUT_NONE, MACH_PORT_NULL);
    if (mr != MACH_MSG_SUCCESS) {
        return LIMEN_RELAY_MACH_FAILURE;
    }
    if (message->header.msgh_id == RELAY_STOP_ID) {
        return LIMEN_RELAY_STOPPED;
    }
    if (message->header.msgh_id != RELAY_MESSAGE_ID ||
        (message->header.msgh_bits & MACH_MSGH_BITS_COMPLEX) != 0 ||
        message->header.msgh_size < sizeof(PlainMessage)) {
        return LIMEN_RELAY_INVALID_ARGUMENT;
    }
    size_t length = message->length;
    size_t available = message->header.msgh_size - sizeof(PlainMessage);
    if (length > available || length > capacity || length > RELAY_MAX_PAYLOAD) {
        return LIMEN_RELAY_TOO_LARGE;
    }
    memcpy(payload, message->payload, length);
    *length_out = length;
    *reply_port_out = message->header.msgh_remote_port;
    return LIMEN_RELAY_OK;
}

int limen_mach_relay_reply(
    uint32_t reply_port, const uint8_t *payload, size_t length, void *surface) {
    if (reply_port == MACH_PORT_NULL || !valid_payload(payload, length)) {
        return LIMEN_RELAY_INVALID_ARGUMENT;
    }
    if (surface == NULL) {
        size_t size = aligned_message_size(sizeof(PlainMessage), length);
        PlainMessage *message = (PlainMessage *)relay_outgoing.bytes;
        memset(message, 0, sizeof(PlainMessage));
        message->header.msgh_bits = MACH_MSGH_BITS(MACH_MSG_TYPE_MOVE_SEND_ONCE, 0);
        message->header.msgh_size = (mach_msg_size_t)size;
        message->header.msgh_remote_port = (mach_port_t)reply_port;
        message->header.msgh_id = RELAY_MESSAGE_ID;
        message->length = (uint32_t)length;
        memcpy(message->payload, payload, length);
        memset(message->payload + length, 0, size - sizeof(PlainMessage) - length);
        mach_msg_return_t mr = mach_msg(
            &message->header, MACH_SEND_MSG | MACH_SEND_TIMEOUT,
            message->header.msgh_size, 0, MACH_PORT_NULL, RELAY_TIMEOUT_MS,
            MACH_PORT_NULL);
        if (mr != MACH_MSG_SUCCESS) {
            fprintf(stderr,
                    "Limen relay plain reply failed: mach=%d port=%u size=%u\\n",
                    mr, (unsigned)reply_port, message->header.msgh_size);
        }
        return mr == MACH_MSG_SUCCESS ? LIMEN_RELAY_OK : LIMEN_RELAY_MACH_FAILURE;
    }

    mach_port_t surface_port = IOSurfaceCreateMachPort((IOSurfaceRef)surface);
    if (surface_port == MACH_PORT_NULL) return LIMEN_RELAY_MACH_FAILURE;
    size_t size = aligned_message_size(sizeof(SurfaceMessage), length);
    SurfaceMessage *message = (SurfaceMessage *)relay_outgoing.bytes;
    memset(message, 0, sizeof(SurfaceMessage));
    message->header.msgh_bits = MACH_MSGH_BITS_COMPLEX |
        MACH_MSGH_BITS(MACH_MSG_TYPE_MOVE_SEND_ONCE, 0);
    message->header.msgh_size = (mach_msg_size_t)size;
    message->header.msgh_remote_port = (mach_port_t)reply_port;
    message->header.msgh_id = RELAY_MESSAGE_ID;
    message->body.msgh_descriptor_count = 1;
    message->surface.name = surface_port;
    message->surface.disposition = MACH_MSG_TYPE_MOVE_SEND;
    message->surface.type = MACH_MSG_PORT_DESCRIPTOR;
    message->length = (uint32_t)length;
    memcpy(message->payload, payload, length);
    memset(message->payload + length, 0, size - sizeof(SurfaceMessage) - length);
    mach_msg_return_t mr = mach_msg(
        &message->header, MACH_SEND_MSG | MACH_SEND_TIMEOUT,
        message->header.msgh_size, 0, MACH_PORT_NULL, RELAY_TIMEOUT_MS,
        MACH_PORT_NULL);
    if (mr != MACH_MSG_SUCCESS) {
        fprintf(stderr,
                "Limen relay surface reply failed: mach=%d port=%u surface_port=%u size=%u\\n",
                mr, (unsigned)reply_port, (unsigned)surface_port,
                message->header.msgh_size);
        (void)mach_port_deallocate(mach_task_self(), surface_port);
    }
    return mr == MACH_MSG_SUCCESS ? LIMEN_RELAY_OK : LIMEN_RELAY_MACH_FAILURE;
}

int limen_mach_relay_call(
    void *opaque, const uint8_t *request, size_t request_length,
    uint8_t *response, size_t response_capacity, size_t *response_length,
    void **surface_out) {
    RelayClient *client = (RelayClient *)opaque;
    if (client == NULL || response == NULL || response_length == NULL ||
        surface_out == NULL || !valid_payload(request, request_length) ||
        response_capacity == 0) {
        return LIMEN_RELAY_INVALID_ARGUMENT;
    }
    *surface_out = NULL;
    *response_length = 0;
    mach_port_t reply = MACH_PORT_NULL;
    kern_return_t kr = mach_port_allocate(mach_task_self(), MACH_PORT_RIGHT_RECEIVE, &reply);
    if (kr != KERN_SUCCESS) return LIMEN_RELAY_MACH_FAILURE;

    size_t request_size = aligned_message_size(sizeof(PlainMessage), request_length);
    PlainMessage *outgoing = (PlainMessage *)relay_outgoing.bytes;
    memset(outgoing, 0, sizeof(PlainMessage));
    outgoing->header.msgh_bits = MACH_MSGH_BITS(
        MACH_MSG_TYPE_COPY_SEND, MACH_MSG_TYPE_MAKE_SEND_ONCE);
    outgoing->header.msgh_size = (mach_msg_size_t)request_size;
    outgoing->header.msgh_remote_port = client->server_port;
    outgoing->header.msgh_local_port = reply;
    outgoing->header.msgh_id = RELAY_MESSAGE_ID;
    outgoing->length = (uint32_t)request_length;
    memcpy(outgoing->payload, request, request_length);
    memset(outgoing->payload + request_length, 0,
           request_size - sizeof(PlainMessage) - request_length);
    uint64_t started = monotonic_ms();
    int stalled = 0;
    int status = LIMEN_RELAY_OK;
    mach_msg_return_t mr = wait_for_peer(
        client, &outgoing->header, 1, 0, reply, started, &stalled, &status);
    if (status != LIMEN_RELAY_OK) {
        fprintf(stderr,
                "Limen relay request send failed: mach=%d server_port=%u reply_port=%u size=%u\n",
                mr, (unsigned)client->server_port, (unsigned)reply,
                (unsigned)request_size);
        (void)mach_port_destruct(mach_task_self(), reply, 0, 0);
        return status;
    }

    size_t allocation = sizeof(relay_incoming);
    SurfaceMessage *incoming = (SurfaceMessage *)relay_incoming.bytes;
    mr = wait_for_peer(client, &incoming->header, 0, (mach_msg_size_t)allocation,
                       reply, started, &stalled, &status);
    (void)mach_port_destruct(mach_task_self(), reply, 0, 0);
    if (status != LIMEN_RELAY_OK) {
        fprintf(stderr,
                "Limen relay response receive failed: mach=%d status=%d reply_port=%u\n",
                mr, status, (unsigned)reply);
        return status;
    }
    if (incoming->header.msgh_id != RELAY_MESSAGE_ID) {
        return LIMEN_RELAY_INVALID_ARGUMENT;
    }

    uint32_t length = 0;
    const uint8_t *payload = NULL;
    if ((incoming->header.msgh_bits & MACH_MSGH_BITS_COMPLEX) != 0) {
        if (incoming->body.msgh_descriptor_count != 1 ||
            incoming->surface.type != MACH_MSG_PORT_DESCRIPTOR ||
            incoming->surface.name == MACH_PORT_NULL ||
            incoming->header.msgh_size < sizeof(SurfaceMessage)) {
            return LIMEN_RELAY_INVALID_ARGUMENT;
        }
        length = incoming->length;
        payload = incoming->payload;
        IOSurfaceRef imported = IOSurfaceLookupFromMachPort(incoming->surface.name);
        (void)mach_port_deallocate(mach_task_self(), incoming->surface.name);
        if (imported == NULL) {
            return LIMEN_RELAY_MACH_FAILURE;
        }
        *surface_out = imported;
        if (length > incoming->header.msgh_size - sizeof(SurfaceMessage)) {
            CFRelease(imported);
            *surface_out = NULL;
            return LIMEN_RELAY_INVALID_ARGUMENT;
        }
    } else {
        PlainMessage *plain = (PlainMessage *)incoming;
        if (incoming->header.msgh_size < sizeof(PlainMessage)) {
            return LIMEN_RELAY_INVALID_ARGUMENT;
        }
        length = plain->length;
        payload = plain->payload;
        if (length > incoming->header.msgh_size - sizeof(PlainMessage)) {
            return LIMEN_RELAY_INVALID_ARGUMENT;
        }
    }
    if (length > response_capacity || length > RELAY_MAX_PAYLOAD) {
        if (*surface_out != NULL) {
            CFRelease((IOSurfaceRef)*surface_out);
            *surface_out = NULL;
        }
        return LIMEN_RELAY_TOO_LARGE;
    }
    memcpy(response, payload, length);
    *response_length = length;
    if (stalled) {
        fprintf(stderr, "LIMEN_PRESENT_RELAY_RECOVERED duration_ms=%llu\n",
                (unsigned long long)(monotonic_ms() - started));
    }
    return LIMEN_RELAY_OK;
}
