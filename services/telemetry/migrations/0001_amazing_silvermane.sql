CREATE TABLE `alerts` (
	`id` text PRIMARY KEY NOT NULL,
	`day` integer NOT NULL,
	`kind` text NOT NULL,
	`detail` text NOT NULL,
	`delivered` integer DEFAULT 0 NOT NULL
);
--> statement-breakpoint
CREATE TABLE `anti_cheat` (
	`app_id` integer PRIMARY KEY NOT NULL,
	`status` text NOT NULL,
	`checked_day` integer NOT NULL
);
--> statement-breakpoint
CREATE TABLE `daily_ratings` (
	`day` integer NOT NULL,
	`app_id` integer NOT NULL,
	`rating` text NOT NULL,
	`count` integer DEFAULT 0 NOT NULL,
	PRIMARY KEY(`day`, `app_id`, `rating`)
);
--> statement-breakpoint
CREATE TABLE `daily_requests` (
	`day` integer NOT NULL,
	`app_id` integer NOT NULL,
	`votes` integer DEFAULT 0 NOT NULL,
	PRIMARY KEY(`day`, `app_id`)
);
--> statement-breakpoint
CREATE TABLE `rating_sessions` (
	`event_id` text PRIMARY KEY NOT NULL,
	`day` integer NOT NULL,
	`app_id` integer NOT NULL
);
--> statement-breakpoint
CREATE TABLE `ratings` (
	`event_id` text PRIMARY KEY NOT NULL,
	`day` integer NOT NULL,
	`app_id` integer NOT NULL,
	`rating` text NOT NULL
);
--> statement-breakpoint
CREATE TABLE `request_votes` (
	`day` integer NOT NULL,
	`app_id` integer NOT NULL,
	`source` text NOT NULL,
	PRIMARY KEY(`day`, `app_id`, `source`)
);
