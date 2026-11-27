/* Limen-only root-surface counters. No screencopy, input or GPU readback.
 * The idle timer lets stopped apps report zero instead of stale FPS. */
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>
#include <time.h>
#include <unistd.h>
#include "view.h"

static struct wl_event_source *limen_telemetry_timer;

static void
limen_json_name(FILE *file, const char *name)
{
	if (!name) { name = ""; }
	size_t len = strlen(name);
	if (len > 480) {
		len = 480;
		while (len && ((unsigned char)name[len] & 0xc0) == 0x80) { --len; }
	}
	fputc('"', file);
	for (size_t i = 0; i < len; ++i) {
		unsigned char c = name[i];
		if (c == '"' || c == '\\') { fputc('\\', file); }
		fputc(c < 32 || c == 127 ? ' ' : c, file);
	}
	fputc('"', file);
}

static int
limen_telemetry_tick(void *data)
{
	struct server *server = data;
	const char *path = getenv("LIMEN_DISPLAY_TELEMETRY");
	struct output *output;
	struct wlr_output *wlr_output = NULL;
	struct view *view = server->active_view;
	const char *app_name = "";
	char temporary[4096];
	struct timespec now;

	wl_event_source_timer_update(limen_telemetry_timer, 500);
	if (!path || snprintf(temporary, sizeof(temporary), "%s.tmp", path) >= (int)sizeof(temporary)) { return 0; }
	wl_list_for_each(output, &server->outputs, link) {
		if (output->wlr_output->enabled) { wlr_output = output->wlr_output; break; }
	}
	if (!wlr_output || clock_gettime(CLOCK_MONOTONIC, &now)) { return 0; }
	if (getenv("LIMEN_FRAME_TRACE")) {
		int callbacks = view && view->surface
			? wl_list_length(&view->surface->current.frame_callback_list) : 0;
		fprintf(stderr, "LIMEN_FRAME_TRACE:%ld.%09ld:heartbeat:pending=%d:needs=%d:callbacks=%d\n",
			(long)now.tv_sec, now.tv_nsec, wlr_output->frame_pending,
			wlr_output->needs_frame, callbacks);
	}
	if (view && view->mapped) {
		app_name = view->app_id && *view->app_id ? view->app_id : view->title;
		if (!app_name || !*app_name) { app_name = "Unnamed window"; }
	}
	FILE *file = fopen(temporary, "w");
	if (!file) { return 0; }
	fprintf(file, "{\"compositor_pid\":%ld,\"sample_ms\":%" PRIu64
		",\"width\":%d,\"height\":%d,\"refresh_millihz\":%d,"
		"\"focus_generation\":%" PRIu64 ",\"buffer_commits\":%" PRIu64 ",\"app_name\":",
		(long)getpid(), (uint64_t)now.tv_sec * 1000 + (uint64_t)now.tv_nsec / 1000000,
		wlr_output->width, wlr_output->height, wlr_output->refresh,
		server->limen_focus_generation, view && view->mapped ? view->limen_buffer_commits : 0);
	limen_json_name(file, app_name);
	fputs("}\n", file);
	int failed = ferror(file);
	if (fclose(file) || failed || rename(temporary, path)) { unlink(temporary); }
	return 0;
}

static void
limen_telemetry_start(struct server *server)
{
	if (!getenv("LIMEN_DISPLAY_TELEMETRY")) { return; }
	limen_telemetry_timer = wl_event_loop_add_timer(server->wl_event_loop, limen_telemetry_tick, server);
	if (limen_telemetry_timer) { wl_event_source_timer_update(limen_telemetry_timer, 500); }
}
