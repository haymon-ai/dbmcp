-- Seed schema and data for MySQL/MariaDB
-- This file is mounted to /docker-entrypoint-initdb.d/ and auto-executed on first start

-- Allow non-deterministic stored functions to be created without each function
-- explicitly declaring DETERMINISTIC / NO SQL / READS SQL DATA. The seed
-- intentionally exercises a NOT DETERMINISTIC + MODIFIES SQL DATA function
-- (`recalc_order_total_v2`) to cover spec FR-004 acceptance values.
SET GLOBAL log_bin_trust_function_creators = 1;

-- app database

DROP DATABASE IF EXISTS `app`;
CREATE DATABASE `app`;

CREATE TABLE `app`.`users` (
    `id` INT AUTO_INCREMENT PRIMARY KEY,
    `name` VARCHAR(100) NOT NULL COMMENT 'Display name; trimmed by trigger on insert.',
    `email` VARCHAR(255) NOT NULL UNIQUE,
    `display_name` VARCHAR(400) GENERATED ALWAYS AS (CONCAT(`name`, ' <', `email`, '>')) STORED,
    `phone` VARCHAR(40),
    `ssn` VARCHAR(20),
    `tax_id` VARCHAR(20),
    `credit_card` VARCHAR(25),
    `iban` VARCHAR(40),
    `city` VARCHAR(80),
    `employer` VARCHAR(120),
    `nationality` VARCHAR(60),
    `bio` TEXT,
    `notes` TEXT,
    `metadata` JSON,
    `created_at` TIMESTAMP DEFAULT CURRENT_TIMESTAMP
) ENGINE=InnoDB;

CREATE TABLE `app`.`posts` (
    `id` INT AUTO_INCREMENT PRIMARY KEY,
    `user_id` INT NOT NULL,
    `title` VARCHAR(255) NOT NULL,
    `body` TEXT COMMENT 'Markdown-encoded post body.',
    `published` TINYINT(1) DEFAULT 0,
    CONSTRAINT `fk_posts_user` FOREIGN KEY (`user_id`) REFERENCES `app`.`users`(`id`),
    CONSTRAINT `posts_user_id_positive` CHECK (`user_id` > 0),
    UNIQUE KEY `posts_user_title_uidx` (`user_id`, `title`),
    KEY `posts_published_idx` (`published`, `id`),
    FULLTEXT KEY `posts_body_fts` (`body`)
) ENGINE=InnoDB COMMENT='Blog post entries.';

CREATE TABLE `app`.`tags` (
    `id` INT AUTO_INCREMENT PRIMARY KEY,
    `name` VARCHAR(50) NOT NULL UNIQUE
) ENGINE=InnoDB;

CREATE TABLE `app`.`post_tags` (
    `post_id` INT NOT NULL,
    `tag_id` INT NOT NULL,
    PRIMARY KEY (`post_id`, `tag_id`),
    CONSTRAINT `fk_post_tags_post` FOREIGN KEY (`post_id`) REFERENCES `app`.`posts`(`id`),
    CONSTRAINT `fk_post_tags_tag` FOREIGN KEY (`tag_id`) REFERENCES `app`.`tags`(`id`)
) ENGINE=InnoDB;

-- App sample data

INSERT INTO `app`.`users` (`name`, `email`, `phone`, `ssn`, `tax_id`, `credit_card`, `iban`, `city`, `employer`, `nationality`, `bio`, `notes`, `metadata`) VALUES
    ('Alice Johnson', 'alice@example.com', '+14155552671', '078-05-1123', NULL, '4111111111111111', 'GB82WEST12345698765432', 'San Francisco', 'Acme Corporation', 'American',
     'Alice Johnson is a software engineer from San Francisco who works at Acme Corporation. An American citizen, she frequently visits the Golden Gate Bridge. Call her at +14155552671 or email alice@example.com.',
     'Customer Alice paid with card 4111111111111111. SSN on file 078-05-1123. Refund IBAN GB82WEST12345698765432. Callback phone +14155552671.',
     '{"contact":{"name":"Alice Johnson","email":"alice@example.com","phone":"+14155552671"},"address":{"city":"San Francisco","country":"USA"}}'),
    ('Bob Smith', 'bob@example.com', '+44 20 7946 0958', NULL, NULL, '5555555555554444', 'BE62510007547061', 'London', 'Siemens', 'British',
     'Bob Smith, a British national, lives in London and is employed at Siemens. He often meets clients at the British Museum. Reach Bob at bob@example.com; phone +44 20 7946 0958.',
     'Bob Smith called from phone +44 20 7946 0958 about a refund. Card 5555555555554444. No SSN on file.',
     '{"contact":{"name":"Bob Smith","email":"bob@example.com","phone":"+44 20 7946 0958"},"address":{"city":"London","country":"United Kingdom"}}'),
    ('Charlie Brown', 'charlie@example.com', '+49 30 12345678', NULL, '12345678903', '371449635398431', 'DE89370400440532013000', 'Berlin', 'Deutsche Bank', 'German',
     'Charlie Brown grew up in Berlin and works as an analyst at Deutsche Bank. A German citizen, Charlie volunteers at the Red Cross and often walks past the Brandenburg Gate. Email charlie@example.com or call +49 30 12345678.',
     'Charlie Brown German tax ID 12345678903. Paid via Amex card 371449635398431. IBAN DE89370400440532013000.',
     '{"contact":{"name":"Charlie Brown","email":"charlie@example.com","phone":"+49 30 12345678"},"address":{"city":"Berlin","country":"Germany"},"taxId":"12345678903"}');

INSERT INTO `app`.`posts` (`user_id`, `title`, `body`, `published`) VALUES
    (1, 'Getting Started with SQL', 'An introduction to SQL databases.', 1),
    (1, 'Advanced Queries', 'Deep dive into complex SQL queries.', 1),
    (2, 'Database Design', 'Best practices for schema design.', 1),
    (2, 'Draft Post', 'This is still a work in progress.', 0),
    (3, 'My First Post', 'Hello world from Charlie!', 0);

INSERT INTO `app`.`tags` (`name`) VALUES
    ('sql'),
    ('tutorial'),
    ('design'),
    ('beginner');

INSERT INTO `app`.`post_tags` (`post_id`, `tag_id`) VALUES
    (1, 1),
    (1, 2),
    (1, 4),
    (2, 1),
    (3, 3),
    (3, 1);

CREATE TABLE `app`.`temporal` (
    `id` INT AUTO_INCREMENT PRIMARY KEY,
    `date` DATE NOT NULL,
    `time` TIME NOT NULL,
    `datetime` DATETIME NOT NULL,
    `timestamp` TIMESTAMP NOT NULL
) ENGINE=InnoDB;

CREATE TABLE `app`.`binary_samples` (
    `id` INT AUTO_INCREMENT PRIMARY KEY,
    `blob` BLOB NOT NULL,
    `varbinary` VARBINARY(16) NOT NULL,
    `text_bin` TEXT CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NOT NULL,
    `point` POINT NULL
) ENGINE=InnoDB;

-- Audit log written to by the posts_after_insert trigger.
CREATE TABLE `app`.`posts_audit` (
    `id` INT AUTO_INCREMENT PRIMARY KEY,
    `post_id` INT NOT NULL,
    `created_at` TIMESTAMP DEFAULT CURRENT_TIMESTAMP
) ENGINE=InnoDB;

-- Numeric round-trip fixtures — exercises spec 092 (issue #141). DECIMAL,
-- FLOAT, and DOUBLE columns must come back through readQuery as real values
-- with exact precision, not silent nulls. Includes a value beyond f64
-- precision to verify the value-driven JSON shape rule (number when safe,
-- string when out of range) and an explicit-NULL row. `flag` and `uflag` are
-- TINYINT(1), which sqlx names BOOLEAN.
CREATE TABLE `app`.`numeric_samples` (
    `id`         INT AUTO_INCREMENT PRIMARY KEY,
    `label`      VARCHAR(64) NOT NULL,
    `d_small`    DECIMAL(10, 2) NULL,
    `d_int`      DECIMAL(10, 0) NULL,
    `d_overflow` DECIMAL(38, 10) NULL,
    `f`          FLOAT NULL,
    `dbl`        DOUBLE NULL,
    `u_tiny`     TINYINT UNSIGNED NULL,
    `u_small`    SMALLINT UNSIGNED NULL,
    `u_medium`   MEDIUMINT UNSIGNED NULL,
    `u_int`      INT UNSIGNED NULL,
    `u_big`      BIGINT UNSIGNED NULL,
    `yr`         YEAR NULL,
    `bits`       BIT(8) NULL,
    `flag`       TINYINT(1) NULL,
    `uflag`      TINYINT(1) UNSIGNED NULL
) ENGINE=InnoDB;

INSERT INTO `app`.`numeric_samples` (`label`, `d_small`, `d_int`, `d_overflow`, `f`, `dbl`) VALUES
    ('basic',         123.45, 42, 1.5,                                1.5,    2.5),
    ('trailing_zero', 1.20,   10, 0.1,                                0.5,    1.0),
    ('negative',     -99.99, -7,  -123.45,                           -1.5,   -2.5),
    ('overflow',      0.01,   1,  12345678901234567890.1234567890,    1.5,    1e100),
    ('all_null',      NULL,   NULL, NULL,                             NULL,   NULL);

UPDATE `app`.`numeric_samples`
    SET `u_tiny` = 255, `u_small` = 65535, `u_medium` = 16777215, `u_int` = 4294967295,
        `u_big` = 18446744073709551615, `yr` = 2155, `bits` = b'10101010', `flag` = 5, `uflag` = 200
    WHERE `label` = 'basic';

-- Partitioned table — exercises the kind: "PARTITIONED_TABLE" detection path.
-- The primary key includes `year` because MySQL requires every UNIQUE key to
-- include the partitioning column.
CREATE TABLE `app`.`events_by_year` (
    `id` BIGINT NOT NULL AUTO_INCREMENT,
    `year` SMALLINT NOT NULL,
    `payload` TEXT,
    PRIMARY KEY (`id`, `year`)
) ENGINE=InnoDB
PARTITION BY RANGE (`year`) (
    PARTITION `p_pre_2025` VALUES LESS THAN (2025),
    PARTITION `p_future` VALUES LESS THAN MAXVALUE
);

-- Key column names holding the characters JSON escapes: `"` and `\`.
CREATE TABLE `app`.`escaped_names` (
    `quo"te` INT NOT NULL PRIMARY KEY,
    `back\slash` INT,
    UNIQUE KEY `escaped_names_uidx` (`back\slash`, `quo"te`),
    CONSTRAINT `fk_escaped_names` FOREIGN KEY (`back\slash`) REFERENCES `app`.`escaped_names`(`quo"te`)
) ENGINE=InnoDB;

-- MariaDB has no expression indexes and skips the version comment.
CREATE TABLE `app`.`expression_indexes` (
    `id` INT PRIMARY KEY,
    `name` VARCHAR(20)
    /*!80013 ,
    KEY `expression_only` ((LOWER(`name`))),
    KEY `expression_mixed` (`name`(3), (`id` + 1)),
    KEY `expression_literal` ((CONCAT(`name`, 'it''s a \\ "b"'))),
    KEY `expression_non_ascii` ((CONCAT(`name`, _utf8mb4 X'C380E282AC'))) */
) ENGINE=InnoDB;

CREATE TABLE `app`.`multi_event` (`id` INT PRIMARY KEY, `a` INT, `b``c` INT) ENGINE=InnoDB;

-- The most columns a key can have, each with the longest name allowed.
CREATE TABLE `app`.`long_names` (
    `c01xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx` TINYINT,
    `c02xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx` TINYINT,
    `c03xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx` TINYINT,
    `c04xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx` TINYINT,
    `c05xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx` TINYINT,
    `c06xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx` TINYINT,
    `c07xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx` TINYINT,
    `c08xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx` TINYINT,
    `c09xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx` TINYINT,
    `c10xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx` TINYINT,
    `c11xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx` TINYINT,
    `c12xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx` TINYINT,
    `c13xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx` TINYINT,
    `c14xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx` TINYINT,
    `c15xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx` TINYINT,
    `c16xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx` TINYINT,
    KEY `long_names_idx` (
        `c01xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx`,
        `c02xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx`,
        `c03xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx`,
        `c04xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx`,
        `c05xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx`,
        `c06xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx`,
        `c07xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx`,
        `c08xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx`,
        `c09xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx`,
        `c10xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx`,
        `c11xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx`,
        `c12xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx`,
        `c13xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx`,
        `c14xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx`,
        `c15xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx`,
        `c16xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx`
    )
) ENGINE=InnoDB;

-- Sample data: 1 temporal row
INSERT INTO `app`.`temporal` (`id`, `date`, `time`, `datetime`, `timestamp`) VALUES
    (1, '2026-04-20', '14:30:00', '2026-04-20 14:30:00', '2026-04-20 14:30:00');

-- Zero dates (allowed only without strict mode) and a TIME beyond 24 hours.
SET @seed_sql_mode = @@SESSION.sql_mode;
SET SESSION sql_mode = '';
INSERT INTO `app`.`temporal` (`id`, `date`, `time`, `datetime`, `timestamp`) VALUES
    (2, '0000-00-00', '838:59:59', '0000-00-00 00:00:00', '0000-00-00 00:00:00');
SET SESSION sql_mode = @seed_sql_mode;

-- Sample data: 1 binary row holding valid UTF-8 in every text and blob column.
INSERT INTO `app`.`binary_samples` (`id`, `blob`, `varbinary`, `text_bin`, `point`) VALUES
    (1, 'hello', 'hello', 'hello', ST_GeomFromText('POINT(1 2)'));

-- Views

CREATE VIEW `app`.`active_users` AS
    SELECT `id`, `name`, `email` FROM `app`.`users`;

CREATE VIEW `app`.`published_posts` AS
    SELECT `id`, `user_id`, `title` FROM `app`.`posts` WHERE `published` = 1;

-- Additional views — exercise FR-001 search semantics and FR-004 detailed-mode
-- field coverage. Five `*active*` views in total (counting the existing
-- `active_users` above) so search="active" returns exactly five hits.
-- Bodies use only standard SQL constructs that work on both MySQL 9 and
-- MariaDB 12. No `ALGORITHM=` clause (MariaDB-only column not surfaced
-- per FR-006).

-- Non-updatable due to expression column (UPPER) — exercises updatable=false.
CREATE VIEW `app`.`active_users_v2` AS
    SELECT `id`, UPPER(`name`) AS `name` FROM `app`.`users`;

-- Non-updatable due to GROUP BY + aggregate — exercises updatable=false
-- (Acceptance Scenario 4). MySQL's `IS_UPDATABLE` reports `YES` for many
-- simple JOINs (any single underlying table is still updatable through
-- the view), but a `GROUP BY` aggregate view is unconditionally
-- non-updatable on both MySQL 9 and MariaDB 12.
CREATE VIEW `app`.`active_orders` AS
    SELECT `p`.`user_id`, COUNT(*) AS `post_count`
    FROM `app`.`posts` `p`
    WHERE `p`.`published` = 1
    GROUP BY `p`.`user_id`;

-- Updatable view with `WITH CASCADED CHECK OPTION` — exercises checkOption="CASCADED".
CREATE VIEW `app`.`active_users_with_check_cascaded` AS
    SELECT `id`, `name`, `email` FROM `app`.`users` WHERE `id` > 0
    WITH CASCADED CHECK OPTION;

-- Updatable view with `WITH LOCAL CHECK OPTION` — exercises checkOption="LOCAL".
CREATE VIEW `app`.`active_users_with_check_local` AS
    SELECT `id`, `name`, `email` FROM `app`.`users` WHERE `id` > 0
    WITH LOCAL CHECK OPTION;

-- SQL SECURITY DEFINER view — exercises security="DEFINER".
CREATE SQL SECURITY DEFINER VIEW `app`.`archived_users` AS
    SELECT `id`, `name`, `email` FROM `app`.`users`;

-- SQL SECURITY INVOKER view — exercises security="INVOKER" (the engine default
-- is DEFINER, so this requires an explicit clause).
CREATE SQL SECURITY INVOKER VIEW `app`.`archived_users_invoker` AS
    SELECT `id`, `name`, `email` FROM `app`.`users`;

-- Multi-line / CTE-style body — exercises the spec Edge Case "view definitions
-- can be very large; faithful pass-through of VIEW_DEFINITION is required".
-- MySQL/MariaDB normalise CTE syntax to derived-table form in VIEW_DEFINITION,
-- so the round-trip assertion checks for the engine-canonicalised body, not
-- the literal source text.
CREATE VIEW `app`.`user_metrics_cte` AS
    SELECT `u`.`id`,
           `u`.`name`,
           (SELECT COUNT(*) FROM `app`.`posts` `p`
            WHERE `p`.`user_id` = `u`.`id`) AS `post_count`
    FROM `app`.`users` `u`;

-- Triggers

CREATE TRIGGER `app`.`users_before_insert` BEFORE INSERT ON `app`.`users`
    FOR EACH ROW SET NEW.`name` = TRIM(NEW.`name`);

CREATE TRIGGER `app`.`posts_before_update` BEFORE UPDATE ON `app`.`posts`
    FOR EACH ROW SET NEW.`title` = TRIM(NEW.`title`);

CREATE TRIGGER `app`.`posts_after_insert` AFTER INSERT ON `app`.`posts`
    FOR EACH ROW INSERT INTO `app`.`posts_audit`(`post_id`) VALUES (NEW.`id`);

-- Audit-named triggers — exercise FR-001 search semantics. One per event
-- (INSERT, UPDATE, DELETE) on `posts` plus one on `users` for cross-table search.
CREATE TRIGGER `app`.`posts_audit_after_insert` AFTER INSERT ON `app`.`posts`
    FOR EACH ROW INSERT INTO `app`.`posts_audit`(`post_id`) VALUES (NEW.`id`);

CREATE TRIGGER `app`.`posts_audit_after_update` AFTER UPDATE ON `app`.`posts`
    FOR EACH ROW INSERT INTO `app`.`posts_audit`(`post_id`) VALUES (NEW.`id`);

CREATE TRIGGER `app`.`posts_audit_after_delete` AFTER DELETE ON `app`.`posts`
    FOR EACH ROW INSERT INTO `app`.`posts_audit`(`post_id`) VALUES (OLD.`id`);

-- Single-statement body with a literal newline + single quote inside a
-- string literal — exercises the spec edge case "trigger body contains
-- literal newlines or quote characters" without needing DELIMITER directives.
CREATE TRIGGER `app`.`users_audit_after_insert` AFTER INSERT ON `app`.`users`
    FOR EACH ROW INSERT INTO `app`.`posts_audit`(`post_id`)
    SELECT NEW.`id` FROM DUAL WHERE 'a note
spans two lines' IS NOT NULL;

-- One trigger on several events: only MariaDB 12.0 and later run this comment.
/*M!120000 CREATE TRIGGER `app`.`multi_event_before_write` BEFORE INSERT OR UPDATE OR DELETE ON `app`.`multi_event`
    FOR EACH ROW SET @multi_event = 1 */;

-- Update triggers limited to some columns: MariaDB 11.8 and later, on several events 12.0 and later.
/*M!110800 CREATE TRIGGER `app`.`update_of_single` BEFORE UPDATE OF a, `b``c` ON `app`.`multi_event`
    FOR EACH ROW SET @update_of = 1 */;
/*M!120000 CREATE TRIGGER `app`.`update_of_multi` BEFORE DELETE OR INSERT OR UPDATE OF `b``c` ON `app`.`multi_event`
    FOR EACH ROW SET @update_of = 1 */;
-- `SHOW CREATE TRIGGER` returns this body's byte as it is, which is not valid UTF-8.
/*M!110800 EXECUTE IMMEDIATE CONCAT('CREATE TRIGGER `app`.`update_of_raw_byte` BEFORE UPDATE OF a ON `app`.`multi_event`
    FOR EACH ROW SET @update_of = _binary''', X'FF', '''') */;

-- Note: MySQL/MariaDB enforce per-schema trigger-name uniqueness via the
-- `(TRIGGER_SCHEMA, TRIGGER_NAME)` primary key on `information_schema.TRIGGERS`,
-- so `ORDER BY TRIGGER_NAME` alone is a total order for a single-schema
-- listing — no tiebreaker columns are needed and none are emitted. The
-- integration test asserts deterministic name-ordering across consecutive
-- calls as a regression guard.

-- Stored functions & procedures (single-statement bodies so no DELIMITER needed)

CREATE FUNCTION `app`.`calc_total`(n INT) RETURNS INT DETERMINISTIC RETURN n * 2;

CREATE FUNCTION `app`.`double_it`(n INT) RETURNS INT DETERMINISTIC RETURN n + n;

-- *order* search-target functions — exercise FR-001 search semantics + FR-004
-- detailed-mode `sqlDataAccess` / `deterministic` / `security` / `description`
-- coverage. Single-statement bodies (no DELIMITER required).

CREATE FUNCTION `app`.`calc_order_total`(order_id INT) RETURNS DECIMAL(12,2)
    DETERMINISTIC
    READS SQL DATA
    SQL SECURITY INVOKER
    COMMENT 'Sums line items for an order'
    RETURN (SELECT COALESCE(MAX(`id`), 0) FROM `app`.`posts` WHERE `id` = order_id);

CREATE FUNCTION `app`.`calc_order_subtotal`(order_id INT, exclude_title VARCHAR(64)) RETURNS DECIMAL(12,2)
    DETERMINISTIC
    READS SQL DATA
    SQL SECURITY INVOKER
    COMMENT 'Sums line items for an order, excluding one title'
    RETURN (SELECT COALESCE(MAX(`id`), 0) FROM `app`.`posts` WHERE `id` = order_id AND `title` <> exclude_title);

CREATE FUNCTION `app`.`recalc_order_total_v2`(order_id INT) RETURNS DECIMAL(12,2)
    NOT DETERMINISTIC
    MODIFIES SQL DATA
    SQL SECURITY DEFINER
    COMMENT 'Recomputes and writes back the orders.total cache (v2)'
    RETURN order_id * 2;

-- Zero-parameter function with NO_SQL access flavour, no COMMENT (exercises
-- the `description === null` coercion in FR-004 acceptance #6).
CREATE FUNCTION `app`.`current_pricing_version`() RETURNS INT
    DETERMINISTIC
    NO SQL
    SQL SECURITY INVOKER
    RETURN 7;

-- Body containing literal newline + escaped single quote — exercises spec
-- Edge Case "function body containing literal newlines, quote characters".
CREATE FUNCTION `app`.`format_audit_note`(order_id INT) RETURNS VARCHAR(512)
    DETERMINISTIC
    NO SQL
    SQL SECURITY INVOKER
    COMMENT 'Returns a multi-line note for the audit log'
    RETURN CONCAT('order ', order_id, '\nnote: contains a quote '' and a newline');

CREATE PROCEDURE `app`.`archive_user`(IN uid INT)
    UPDATE `app`.`users` SET `name` = CONCAT(`name`, ' (archived)') WHERE `id` = uid;

CREATE PROCEDURE `app`.`touch_post`(IN pid INT)
    UPDATE `app`.`posts` SET `title` = `title` WHERE `id` = pid;

-- *archive* / *order* search-target procedures — exercise FR-001 search
-- semantics and FR-004 detailed-mode coverage (parameter modes, deterministic
-- flag, sqlDataAccess classification, security mode, comment handling).
-- Single-statement bodies (no DELIMITER required).

CREATE PROCEDURE `app`.`archive_order_history`(IN order_id INT)
    DETERMINISTIC
    CONTAINS SQL
    SQL SECURITY INVOKER
    COMMENT 'Archives an order history row'
    UPDATE `app`.`posts` SET `title` = `title` WHERE `id` = order_id;

CREATE PROCEDURE `app`.`archive_order`(IN n INT, OUT archived_count INT)
    DETERMINISTIC
    MODIFIES SQL DATA
    SQL SECURITY INVOKER
    COMMENT 'Archives an order and returns the count'
    SET archived_count = n * 2;

CREATE PROCEDURE `app`.`purge_order_archive`(INOUT counter INT)
    NOT DETERMINISTIC
    READS SQL DATA
    SQL SECURITY INVOKER
    SET counter = (SELECT COALESCE(MAX(`id`), 0) FROM `app`.`posts`);

CREATE PROCEDURE `app`.`compute_user_metrics`(
    IN uid INT,
    OUT metric_total DECIMAL(10,2) UNSIGNED,
    INOUT metric_avg DECIMAL(10,2)
)
    DETERMINISTIC
    NO SQL
    SQL SECURITY DEFINER
    COMMENT 'Multi-mode parameter fixture'
    SET metric_total = uid * 1.5;

CREATE PROCEDURE `app`.`long_parameters`(
    IN p01xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx INT,
    IN p02xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx INT,
    IN p03xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx INT,
    IN p04xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx INT,
    IN p05xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx INT,
    IN p06xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx INT,
    IN p07xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx INT,
    IN p08xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx INT,
    IN p09xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx INT,
    IN p10xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx INT,
    IN p11xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx INT,
    IN p12xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx INT,
    IN p13xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx INT,
    IN p14xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx INT,
    IN p15xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx INT,
    IN p16xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx INT
)
    DO 0;

-- Zero-parameter procedure with body containing a literal newline + escaped
-- single quote — exercises spec Edge Case "procedure body containing literal
-- newlines, quote characters".
CREATE PROCEDURE `app`.`no_arg_proc`()
    DETERMINISTIC
    NO SQL
    SQL SECURITY INVOKER
    COMMENT 'Zero-parameter round-trip fixture'
    SELECT 'first line
second line with quote ''here''' AS note;

-- Column-rule fixtures: `audit` is unruled; `users_with_ssn` reads ruled `ssn` in its body.
CREATE TABLE `app`.`audit` (
    `id` INT AUTO_INCREMENT PRIMARY KEY,
    `user_id` INT,
    `action` VARCHAR(40),
    `note` TEXT
) ENGINE=InnoDB;

INSERT INTO `app`.`audit` (`user_id`, `action`, `note`) VALUES
    (1, 'login', 'ok'),
    (2, 'logout', NULL);

CREATE TABLE `app`.`orders` (
    `id` INT AUTO_INCREMENT PRIMARY KEY,
    `user_id` INT NOT NULL,
    `customer_email` VARCHAR(255)
) ENGINE=InnoDB;

INSERT INTO `app`.`orders` (`user_id`, `customer_email`) VALUES
    (1, 'alice@example.com'),
    (2, 'bob@example.com');

-- Trigger-free write targets whose `email` is hashed like `users.email`.
-- `policy_hashed.email` is declared `DEFAULT NULL`, which `MariaDB` reports
-- as the text `NULL`: no default.
CREATE TABLE `app`.`policy_hashed` (
    `id` INT PRIMARY KEY,
    `email` VARCHAR(255) DEFAULT NULL
) ENGINE=InnoDB;

INSERT INTO `app`.`policy_hashed` (`id`, `email`) VALUES
    (1, 'alice@example.com'),
    (2, 'bob@example.com');

CREATE TABLE `app`.`policy_hashed_copy` (
    `id` INT PRIMARY KEY,
    `email` VARCHAR(255)
) ENGINE=InnoDB;

-- Trigger-free write targets whose `phone` and `note` are masked like `users.phone`.
CREATE TABLE `app`.`policy_masked` (
    `id` INT PRIMARY KEY,
    `phone` VARCHAR(255),
    `note` VARCHAR(255)
) ENGINE=InnoDB;

INSERT INTO `app`.`policy_masked` (`id`, `phone`, `note`) VALUES
    (1, '+14155552671', 'first note'),
    (2, '+44 20 7946 0958', 'second note');

CREATE TABLE `app`.`policy_masked_copy` (
    `id` INT PRIMARY KEY,
    `phone` VARCHAR(255)
) ENGINE=InnoDB;

CREATE TABLE `app`.`policy_hashed_default` (
    `id` INT PRIMARY KEY,
    `email` VARCHAR(255) DEFAULT 'x@example.com'
) ENGINE=InnoDB;

CREATE TABLE `app`.`policy_hashed_generated` (
    `id` INT PRIMARY KEY,
    `name` VARCHAR(100),
    `email` VARCHAR(255) GENERATED ALWAYS AS (CONCAT(`name`, '@example.com')) STORED
) ENGINE=InnoDB;

CREATE TABLE `app`.`policy_hashed_on_update` (
    `id` INT PRIMARY KEY,
    `email` TIMESTAMP NULL DEFAULT NULL ON UPDATE CURRENT_TIMESTAMP
) ENGINE=InnoDB;

-- `ON UPDATE CASCADE` copies `policy_cascade_parent.k` (unruled) into the
-- hashed `policy_cascade_child.k`.
CREATE TABLE `app`.`policy_cascade_parent` (
    `k` VARCHAR(255) PRIMARY KEY
) ENGINE=InnoDB;

INSERT INTO `app`.`policy_cascade_parent` (`k`) VALUES ('alice@example.com');

CREATE TABLE `app`.`policy_cascade_child` (
    `id` INT PRIMARY KEY,
    `k` VARCHAR(255),
    FOREIGN KEY (`k`) REFERENCES `app`.`policy_cascade_parent` (`k`) ON UPDATE CASCADE
) ENGINE=InnoDB;

INSERT INTO `app`.`policy_cascade_child` (`id`, `k`) VALUES (1, 'alice@example.com');

-- A hashed `email` on a table with a trigger.
CREATE TABLE `app`.`policy_hashed_trigger` (
    `id` INT PRIMARY KEY,
    `email` VARCHAR(255)
) ENGINE=InnoDB;

CREATE TRIGGER `app`.`policy_hashed_trigger_fill` BEFORE INSERT ON `app`.`policy_hashed_trigger`
    FOR EACH ROW SET NEW.`email` = NEW.`email`;

-- A hashed JSON document (MariaDB stores `JSON` as text), in two key orders
-- and spacings.
CREATE TABLE `app`.`policy_json` (
    `id` INT PRIMARY KEY,
    `doc` JSON
) ENGINE=InnoDB;

INSERT INTO `app`.`policy_json` (`id`, `doc`) VALUES
    (1, '{"theme":"dark","alice@example.com":{"note":"call me"}}'),
    (2, '{ "alice@example.com": {"note": "call me"}, "theme": "dark" }');

-- Write targets whose `id` is redacted, and one whose `id` is unruled, for `lastInsertId`.
CREATE TABLE `app`.`policy_ruled_id` (
    `id` INT AUTO_INCREMENT PRIMARY KEY,
    `name` VARCHAR(50)
) ENGINE=InnoDB;

CREATE TABLE `app`.`policy_ruled_id_copy` (
    `id` INT AUTO_INCREMENT PRIMARY KEY,
    `name` VARCHAR(50)
) ENGINE=InnoDB;

CREATE TABLE `app`.`policy_unruled_id` (
    `id` INT AUTO_INCREMENT PRIMARY KEY,
    `name` VARCHAR(50)
) ENGINE=InnoDB;

CREATE VIEW `app`.`users_with_ssn` AS
    SELECT `id`, `name` FROM `app`.`users` WHERE `ssn` IS NOT NULL;

-- `policy_viewer` may read `app` but not view bodies (no `SHOW VIEW`), so
-- `VIEW_DEFINITION` is empty for it.
CREATE USER IF NOT EXISTS 'policy_viewer'@'%';
GRANT SELECT ON `app`.* TO 'policy_viewer'@'%';

-- analytics database

DROP DATABASE IF EXISTS `analytics`;
CREATE DATABASE `analytics`;

CREATE TABLE `analytics`.`events` (
    `id` INT AUTO_INCREMENT PRIMARY KEY,
    `name` VARCHAR(100) NOT NULL,
    `payload` TEXT,
    `created_at` TIMESTAMP DEFAULT CURRENT_TIMESTAMP
) ENGINE=InnoDB;

INSERT INTO `analytics`.`events` (`name`, `payload`) VALUES
    ('signup', '{"user": "alice"}'),
    ('login', '{"user": "bob"}');

-- canary database (used by drop_database tests)

DROP DATABASE IF EXISTS `canary`;
CREATE DATABASE `canary`;
