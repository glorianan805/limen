CREATE TABLE `daily_shader_uploads` (
	`day` integer PRIMARY KEY NOT NULL,
	`uploads` integer DEFAULT 0 NOT NULL,
	`bytes` integer DEFAULT 0 NOT NULL
);
