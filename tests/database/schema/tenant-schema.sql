CREATE TABLE `migrations`(
  `id` integer primary key autoincrement not null,
  `migration` varchar not null,
  `batch` integer not null
);
CREATE TABLE `projects`(
  `id` integer primary key autoincrement not null,
  `name` varchar not null,
  `created_at` datetime null,
  `updated_at` datetime null
);
CREATE TABLE `cache`(
  `key` varchar not null,
  `value` text not null,
  `expiration` datetime not null,
  primary key(`key`)
);
CREATE INDEX `cache_expiration_index` on `cache`(`expiration`);
CREATE TABLE `cache_locks`(
  `key` varchar not null,
  `owner` varchar not null,
  `expiration` datetime not null,
  primary key(`key`)
);
CREATE INDEX `cache_locks_expiration_index` on `cache_locks`(`expiration`);
CREATE TABLE `users`(
  `id` integer primary key autoincrement not null,
  `name` varchar not null,
  `email` varchar not null,
  `password` varchar not null,
  `remember_token` varchar null,
  `created_at` datetime null,
  `updated_at` datetime null
);
CREATE UNIQUE INDEX `users_email_unique` on `users`(`email`);
CREATE TABLE `settings`(
  `id` integer primary key autoincrement not null,
  `name` varchar not null,
  `value` varchar not null
);

-- The record of whose a database is, as a dump of another tenant's database could hold it. A
-- tenant built from the dump must end up with a record of its own.
CREATE TABLE `tenancy_identity`(
  `tenant_id` varchar(255) not null
);
INSERT INTO tenancy_identity VALUES('999999');

-- Not made by any migration: a tenant that has this table was built from the dump.
CREATE TABLE `from_the_dump`(
  `id` integer primary key autoincrement not null
);

INSERT INTO migrations VALUES(1,'2026_01_01_000000_create_projects_table',1);
INSERT INTO migrations VALUES(2,'2026_01_01_000001_create_cache_table',1);
INSERT INTO migrations VALUES(3,'2026_01_01_000002_create_users_table',1);
INSERT INTO migrations VALUES(4,'2026_01_01_000003_create_settings_table',1);
