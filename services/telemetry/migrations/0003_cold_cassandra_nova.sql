CREATE TABLE `daily_setup` (
	`day` integer NOT NULL,
	`step` text NOT NULL,
	`failure` text NOT NULL,
	`elapsed` text NOT NULL,
	`signed_in` text NOT NULL,
	`count` integer DEFAULT 0 NOT NULL,
	PRIMARY KEY(`day`, `step`, `failure`, `elapsed`, `signed_in`)
);
--> statement-breakpoint
CREATE TABLE `setup_seen` (
	`install_id` text NOT NULL,
	`step` text NOT NULL,
	`day` integer NOT NULL,
	PRIMARY KEY(`install_id`, `step`)
);
