CREATE TABLE `daily_slices` (
	`day` integer NOT NULL,
	`app_id` integer NOT NULL,
	`kind` text NOT NULL,
	`value` text NOT NULL,
	`sessions` integer DEFAULT 0 NOT NULL,
	`sources` integer DEFAULT 0 NOT NULL,
	`worked` integer DEFAULT 0 NOT NULL,
	`interrupted` integer DEFAULT 0 NOT NULL,
	`played_seconds` integer DEFAULT 0 NOT NULL,
	`fps_unknown` integer DEFAULT 0 NOT NULL,
	`fps_under_20` integer DEFAULT 0 NOT NULL,
	`fps_20_30` integer DEFAULT 0 NOT NULL,
	`fps_30_45` integer DEFAULT 0 NOT NULL,
	`fps_45_60` integer DEFAULT 0 NOT NULL,
	`fps_60_90` integer DEFAULT 0 NOT NULL,
	`fps_90_up` integer DEFAULT 0 NOT NULL,
	`first_unknown` integer DEFAULT 0 NOT NULL,
	`first_under_10` integer DEFAULT 0 NOT NULL,
	`first_10_30` integer DEFAULT 0 NOT NULL,
	`first_30_60` integer DEFAULT 0 NOT NULL,
	`first_60_up` integer DEFAULT 0 NOT NULL,
	`converted` integer DEFAULT 0 NOT NULL,
	`fallback` integer DEFAULT 0 NOT NULL,
	`shader_wait_us` integer DEFAULT 0 NOT NULL,
	PRIMARY KEY(`day`, `app_id`, `kind`, `value`)
);
--> statement-breakpoint
CREATE TABLE `slice_sources` (
	`day` integer NOT NULL,
	`app_id` integer NOT NULL,
	`kind` text NOT NULL,
	`value` text NOT NULL,
	`source` text NOT NULL,
	PRIMARY KEY(`day`, `app_id`, `kind`, `value`, `source`)
);
