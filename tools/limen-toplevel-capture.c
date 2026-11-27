// SPDX-License-Identifier: GPL-2.0-only
// Capture lane only. labwc #2968/#3519 reviewed 2026-10-19.
// Assisted-by: LLM
#include <unistd.h>
#include <string.h>
#include <wayland-server-core.h>
#include "labwc.h"
#include "view.h"
#include "foreign-toplevel/foreign.h"
#include "limen-toplevel-capture-v1-protocol.h"

static void
query(struct wl_client *client, struct wl_resource *resource,
		struct wl_resource *selected)
{
	const char *identifier = "";
	if (!strcmp(wl_resource_get_class(selected),
			"zwlr_foreign_toplevel_handle_v1")) {
		struct view *view;
		wl_list_for_each(view, &server.views, link) {
			if (foreign_toplevel_has_resource(view->foreign_toplevel, selected)) {
				identifier = foreign_toplevel_capture_identifier(view->foreign_toplevel);
				break;
			}
		}
	}
	limen_toplevel_capture_manager_v1_send_identity(resource, selected, identifier);
}

static void
destroy(struct wl_client *client, struct wl_resource *resource)
{
	wl_resource_destroy(resource);
}

static const struct limen_toplevel_capture_manager_v1_interface impl = {
	.query = query,
	.destroy = destroy,
};

static void
bind_manager(struct wl_client *client, void *data, uint32_t version, uint32_t id)
{
	uid_t uid;
	wl_client_get_credentials(client, NULL, &uid, NULL);
	if (uid != getuid()) {
		wl_client_post_implementation_error(client, "Capture identity requires compositor owner");
		return;
	}
	struct wl_resource *resource = wl_resource_create(client,
		&limen_toplevel_capture_manager_v1_interface, 1, id);
	if (!resource) {
		wl_client_post_no_memory(client);
		return;
	}
	wl_resource_set_implementation(resource, &impl, NULL, NULL);
}

void
limen_toplevel_capture_init(void)
{
	wl_global_create(server.wl_display,
		&limen_toplevel_capture_manager_v1_interface, 1, NULL, bind_manager);
}
