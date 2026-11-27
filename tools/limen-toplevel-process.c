// SPDX-License-Identifier: GPL-2.0-only
// Local labwc extension; upstream review: labwc/labwc#3519, 2026-10-19.
// Assisted-by: LLM
#include <unistd.h>
#include <string.h>
#include <poll.h>
#include <sys/socket.h>
#include <wayland-server-core.h>
#include <wlr/types/wlr_foreign_toplevel_management_v1.h>
#include <wlr/types/wlr_compositor.h>
#include "config.h"
#include "labwc.h"
#include "view.h"
#include "foreign-toplevel/foreign.h"
#include "limen-toplevel-process-v1-protocol.h"
#if HAVE_XWAYLAND
#include <wlr/xwayland.h>
#include "xwayland.h"
#endif

static void
query(struct wl_client *client, struct wl_resource *resource,
		struct wl_resource *selected)
{
	struct server *compositor = wl_resource_get_user_data(resource);
	uint32_t pid = 0, xid = 0;
	/* Untyped protocol object: never interpret arbitrary resource user data. */
	if (strcmp(wl_resource_get_class(selected),
			"zwlr_foreign_toplevel_handle_v1")) {
		goto done;
	}
	struct view *view;
	wl_list_for_each(view, &compositor->views, link) {
		if (!foreign_toplevel_has_resource(view->foreign_toplevel, selected)) {
			continue;
		}
		if (view->type == LAB_XDG_SHELL_VIEW && view->surface) {
			pid_t peer_pid;
			uid_t peer_uid;
			struct wl_client *peer = wl_resource_get_client(view->surface->resource);
			wl_client_get_credentials(peer, &peer_pid, &peer_uid, NULL);
			/* SO_PEERPIDFD (Linux 6.5+) pins the original socket peer.
			 * A dead peer's numeric PID must never identify its successor.
			 * Older kernels honestly refuse native process identification. */
			int peer_fd = -1;
			socklen_t size = sizeof(peer_fd);
			if (getsockopt(wl_client_get_fd(peer), SOL_SOCKET, 77 /* SO_PEERPIDFD */,
					&peer_fd, &size) == 0) {
				struct pollfd state = {.fd = peer_fd, .events = POLLIN};
				if (peer_uid == getuid() && peer_pid > 1 && poll(&state, 1, 0) == 0) {
					pid = peer_pid;
				}
				close(peer_fd);
			}
		}
#if HAVE_XWAYLAND
		if (view->type == LAB_XWAYLAND_VIEW) {
			struct xwayland_view *xview = wl_container_of(view, xview, base);
			if (xview->xwayland_surface) {
				xid = xview->xwayland_surface->window_id;
			}
		}
#endif
		break;
	}
done:
	limen_toplevel_process_manager_v1_send_process(resource, selected, pid, xid);
}

static void
destroy(struct wl_client *client, struct wl_resource *resource)
{
	wl_resource_destroy(resource);
}

static const struct limen_toplevel_process_manager_v1_interface impl = {
	.query = query,
	.destroy = destroy,
};

static void
bind_manager(struct wl_client *client, void *data, uint32_t version, uint32_t id)
{
	uid_t uid;
	wl_client_get_credentials(client, NULL, &uid, NULL);
	if (uid != getuid()) {
		wl_client_post_implementation_error(client, "Process metadata requires compositor owner");
		return;
	}
	struct wl_resource *resource = wl_resource_create(client,
		&limen_toplevel_process_manager_v1_interface, 1, id);
	if (!resource) {
		wl_client_post_no_memory(client);
		return;
	}
	wl_resource_set_implementation(resource, &impl, data, NULL);
}

void
limen_toplevel_process_init(struct server *compositor)
{
	wl_global_create(compositor->wl_display,
		&limen_toplevel_process_manager_v1_interface, 1, compositor, bind_manager);
}
