SET lock_timeout = '3000ms';

-- expand R0 demo:group: new model
BEGIN;
CREATE TABLE "demo_group" (
  "tenant_id" bigint NOT NULL,
  "id" bigint NOT NULL GENERATED ALWAYS AS IDENTITY (SEQUENCE NAME "demo_group__id__seq" START WITH 1 MAXVALUE 9007199254740991),
  "version" bigint NOT NULL DEFAULT 1,
  "created_at" timestamptz NOT NULL DEFAULT now(),
  "updated_at" timestamptz NOT NULL DEFAULT now(),
  "created_by" bigint,
  "updated_by" bigint,
  "name" text NOT NULL,
  "rank" bigint DEFAULT 10,
  "hidden" boolean DEFAULT false,
  CONSTRAINT "demo_group__id__pk" PRIMARY KEY ("tenant_id", "id"),
  CONSTRAINT "demo_group__name__ck" CHECK (char_length("name") <= 60)
);
ALTER TABLE "demo_group" ENABLE ROW LEVEL SECURITY, FORCE ROW LEVEL SECURITY;
CREATE POLICY "tenant" ON "demo_group" USING ("tenant_id" = (SELECT NULLIF(current_setting('zn.tenant_id', true), '')::bigint)) WITH CHECK ("tenant_id" = (SELECT NULLIF(current_setting('zn.tenant_id', true), '')::bigint));
GRANT SELECT, INSERT, UPDATE, DELETE ON "demo_group" TO "zn_app";
GRANT USAGE, SELECT ON SEQUENCE "demo_group__id__seq" TO "zn_app";
COMMIT;

-- expand R0 demo:item: new model
BEGIN;
CREATE TABLE "demo_item" (
  "tenant_id" bigint NOT NULL,
  "id" bigint NOT NULL GENERATED ALWAYS AS IDENTITY (SEQUENCE NAME "demo_item__id__seq" START WITH 1 MAXVALUE 9007199254740991),
  "version" bigint NOT NULL DEFAULT 1,
  "created_at" timestamptz NOT NULL DEFAULT now(),
  "updated_at" timestamptz NOT NULL DEFAULT now(),
  "created_by" bigint,
  "updated_by" bigint,
  "title" text NOT NULL,
  "email" text,
  "phone" text NOT NULL DEFAULT E'',
  "link" text,
  "body" text,
  "markup" text,
  "enabled" boolean DEFAULT true,
  "weight" bigint DEFAULT 0,
  "ratio" numeric(5, 2) DEFAULT 10.50,
  "unit" bigint NOT NULL,
  "amount" numeric DEFAULT 0,
  "due" date DEFAULT E'2026-12-31',
  "seen_at" timestamptz,
  "state" text NOT NULL DEFAULT E'draft',
  "data" jsonb DEFAULT E'{"source":"web''s"}'::jsonb,
  "attachment__file" bigint,
  "group" bigint,
  "parent" bigint,
  "total" bigint,
  "origin" bigint,
  CONSTRAINT "demo_item__id__pk" PRIMARY KEY ("tenant_id", "id"),
  CONSTRAINT "demo_item__title__ck" CHECK (char_length("title") <= 120),
  CONSTRAINT "demo_item__state__ck" CHECK ("state" IN (E'draft', E'ready'))
);
ALTER TABLE "demo_item" ENABLE ROW LEVEL SECURITY, FORCE ROW LEVEL SECURITY;
CREATE POLICY "tenant" ON "demo_item" USING ("tenant_id" = (SELECT NULLIF(current_setting('zn.tenant_id', true), '')::bigint)) WITH CHECK ("tenant_id" = (SELECT NULLIF(current_setting('zn.tenant_id', true), '')::bigint));
GRANT SELECT, INSERT, UPDATE, DELETE ON "demo_item" TO "zn_app";
GRANT USAGE, SELECT ON SEQUENCE "demo_item__id__seq" TO "zn_app";
COMMIT;

-- expand R0 demo:unit: new model
BEGIN;
CREATE TABLE "demo_unit" (
  "tenant_id" bigint NOT NULL,
  "id" bigint NOT NULL GENERATED ALWAYS AS IDENTITY (SEQUENCE NAME "demo_unit__id__seq" START WITH 1 MAXVALUE 9007199254740991),
  "version" bigint NOT NULL DEFAULT 1,
  "created_at" timestamptz NOT NULL DEFAULT now(),
  "updated_at" timestamptz NOT NULL DEFAULT now(),
  "created_by" bigint,
  "updated_by" bigint,
  "code" text NOT NULL,
  "decimals" bigint NOT NULL DEFAULT 2,
  CONSTRAINT "demo_unit__id__pk" PRIMARY KEY ("tenant_id", "id"),
  CONSTRAINT "demo_unit__code__ck" CHECK (char_length("code") <= 3)
);
ALTER TABLE "demo_unit" ENABLE ROW LEVEL SECURITY, FORCE ROW LEVEL SECURITY;
CREATE POLICY "tenant" ON "demo_unit" USING ("tenant_id" = (SELECT NULLIF(current_setting('zn.tenant_id', true), '')::bigint)) WITH CHECK ("tenant_id" = (SELECT NULLIF(current_setting('zn.tenant_id', true), '')::bigint));
GRANT SELECT, INSERT, UPDATE, DELETE ON "demo_unit" TO "zn_app";
GRANT USAGE, SELECT ON SEQUENCE "demo_unit__id__seq" TO "zn_app";
COMMIT;

-- expand R0 demo:tag: new model
BEGIN;
CREATE TABLE "demo_tag" (
  "tenant_id" bigint NOT NULL,
  "id" bigint NOT NULL GENERATED ALWAYS AS IDENTITY (SEQUENCE NAME "demo_tag__id__seq" START WITH 1 MAXVALUE 9007199254740991),
  "version" bigint NOT NULL DEFAULT 1,
  "created_at" timestamptz NOT NULL DEFAULT now(),
  "updated_at" timestamptz NOT NULL DEFAULT now(),
  "created_by" bigint,
  "updated_by" bigint,
  "name" text NOT NULL,
  "order" bigint,
  CONSTRAINT "demo_tag__id__pk" PRIMARY KEY ("tenant_id", "id")
);
ALTER TABLE "demo_tag" ENABLE ROW LEVEL SECURITY, FORCE ROW LEVEL SECURITY;
CREATE POLICY "tenant" ON "demo_tag" USING ("tenant_id" = (SELECT NULLIF(current_setting('zn.tenant_id', true), '')::bigint)) WITH CHECK ("tenant_id" = (SELECT NULLIF(current_setting('zn.tenant_id', true), '')::bigint));
GRANT SELECT, INSERT, UPDATE, DELETE ON "demo_tag" TO "zn_app";
GRANT USAGE, SELECT ON SEQUENCE "demo_tag__id__seq" TO "zn_app";
COMMIT;

-- expand R0 demo:note: new model
BEGIN;
CREATE TABLE "demo_note" (
  "tenant_id" bigint NOT NULL,
  "id" bigint NOT NULL GENERATED ALWAYS AS IDENTITY (SEQUENCE NAME "demo_note__id__seq" START WITH 1 MAXVALUE 9007199254740991),
  "version" bigint NOT NULL DEFAULT 1,
  "created_at" timestamptz NOT NULL DEFAULT now(),
  "updated_at" timestamptz NOT NULL DEFAULT now(),
  "created_by" bigint,
  "updated_by" bigint,
  "item" bigint NOT NULL,
  "text" text,
  CONSTRAINT "demo_note__id__pk" PRIMARY KEY ("tenant_id", "id")
);
ALTER TABLE "demo_note" ENABLE ROW LEVEL SECURITY, FORCE ROW LEVEL SECURITY;
CREATE POLICY "tenant" ON "demo_note" USING ("tenant_id" = (SELECT NULLIF(current_setting('zn.tenant_id', true), '')::bigint)) WITH CHECK ("tenant_id" = (SELECT NULLIF(current_setting('zn.tenant_id', true), '')::bigint));
GRANT SELECT, INSERT, UPDATE, DELETE ON "demo_note" TO "zn_app";
GRANT USAGE, SELECT ON SEQUENCE "demo_note__id__seq" TO "zn_app";
COMMIT;

-- expand R0 demo:old: new model
BEGIN;
CREATE TABLE "demo_old" (
  "tenant_id" bigint NOT NULL,
  "id" bigint NOT NULL GENERATED ALWAYS AS IDENTITY (SEQUENCE NAME "demo_old__id__seq" START WITH 1 MAXVALUE 9007199254740991),
  "version" bigint NOT NULL DEFAULT 1,
  "created_at" timestamptz NOT NULL DEFAULT now(),
  "updated_at" timestamptz NOT NULL DEFAULT now(),
  "created_by" bigint,
  "updated_by" bigint,
  "code" text,
  "tag" bigint,
  CONSTRAINT "demo_old__id__pk" PRIMARY KEY ("tenant_id", "id")
);
ALTER TABLE "demo_old" ENABLE ROW LEVEL SECURITY, FORCE ROW LEVEL SECURITY;
CREATE POLICY "tenant" ON "demo_old" USING ("tenant_id" = (SELECT NULLIF(current_setting('zn.tenant_id', true), '')::bigint)) WITH CHECK ("tenant_id" = (SELECT NULLIF(current_setting('zn.tenant_id', true), '')::bigint));
GRANT SELECT, INSERT, UPDATE, DELETE ON "demo_old" TO "zn_app";
GRANT USAGE, SELECT ON SEQUENCE "demo_old__id__seq" TO "zn_app";
COMMIT;

-- expand R0 demo_extra:pin: new model
BEGIN;
CREATE TABLE "demo_extra_pin" (
  "tenant_id" bigint NOT NULL,
  "id" bigint NOT NULL GENERATED ALWAYS AS IDENTITY (SEQUENCE NAME "demo_extra_pin__id__seq" START WITH 1 MAXVALUE 9007199254740991),
  "version" bigint NOT NULL DEFAULT 1,
  "created_at" timestamptz NOT NULL DEFAULT now(),
  "updated_at" timestamptz NOT NULL DEFAULT now(),
  "created_by" bigint,
  "updated_by" bigint,
  "item" bigint,
  CONSTRAINT "demo_extra_pin__id__pk" PRIMARY KEY ("tenant_id", "id")
);
ALTER TABLE "demo_extra_pin" ENABLE ROW LEVEL SECURITY, FORCE ROW LEVEL SECURITY;
CREATE POLICY "tenant" ON "demo_extra_pin" USING ("tenant_id" = (SELECT NULLIF(current_setting('zn.tenant_id', true), '')::bigint)) WITH CHECK ("tenant_id" = (SELECT NULLIF(current_setting('zn.tenant_id', true), '')::bigint));
GRANT SELECT, INSERT, UPDATE, DELETE ON "demo_extra_pin" TO "zn_app";
GRANT USAGE, SELECT ON SEQUENCE "demo_extra_pin__id__seq" TO "zn_app";
COMMIT;

-- expand R0 demo:item.tags: new link table
BEGIN;
CREATE TABLE "demo_item__tags" (
  "tenant_id" bigint NOT NULL,
  "source" bigint NOT NULL,
  "target" bigint NOT NULL,
  CONSTRAINT "demo_item__tags__link__pk" PRIMARY KEY ("tenant_id", "source", "target")
);
ALTER TABLE "demo_item__tags" ENABLE ROW LEVEL SECURITY, FORCE ROW LEVEL SECURITY;
CREATE POLICY "tenant" ON "demo_item__tags" USING ("tenant_id" = (SELECT NULLIF(current_setting('zn.tenant_id', true), '')::bigint)) WITH CHECK ("tenant_id" = (SELECT NULLIF(current_setting('zn.tenant_id', true), '')::bigint));
GRANT SELECT, INSERT, UPDATE, DELETE ON "demo_item__tags" TO "zn_app";
COMMIT;

-- expand R0 demo:item.label: new field
ALTER TABLE "demo_item" ADD COLUMN "label" text;

-- expand R0 demo:group: help text
COMMENT ON TABLE "demo_group" IS E'Groups items';

-- expand R0 demo:item: help text
COMMENT ON TABLE "demo_item" IS E'An item''s record: quotes '' and backslashes \\ stay text';

-- expand R0 demo:unit: help text
COMMENT ON TABLE "demo_unit" IS E'A unit of measure';

-- expand R0 demo:tag: help text
COMMENT ON TABLE "demo_tag" IS E'A label';

-- expand R0 demo:note: help text
COMMENT ON TABLE "demo_note" IS E'A note on an item';

-- expand R0 demo:old: help text
COMMENT ON TABLE "demo_old" IS E'Retired in the upgrade fixture';

-- expand R0 demo_extra:pin: help text
COMMENT ON TABLE "demo_extra_pin" IS E'A pin on an item';

-- expand R0 demo:group.name: help text
COMMENT ON COLUMN "demo_group"."name" IS E'Group name';

-- expand R0 demo:group.rank: help text
COMMENT ON COLUMN "demo_group"."rank" IS E'Sort rank';

-- expand R0 demo:group.hidden: help text
COMMENT ON COLUMN "demo_group"."hidden" IS E'Left out of lists';

-- expand R0 demo:item.title: help text
COMMENT ON COLUMN "demo_item"."title" IS E'Item title';

-- expand R0 demo:item.email: help text
COMMENT ON COLUMN "demo_item"."email" IS E'Contact email';

-- expand R0 demo:item.phone: help text
COMMENT ON COLUMN "demo_item"."phone" IS E'Contact phone';

-- expand R0 demo:item.link: help text
COMMENT ON COLUMN "demo_item"."link" IS E'Web address';

-- expand R0 demo:item.body: help text
COMMENT ON COLUMN "demo_item"."body" IS E'Free text';

-- expand R0 demo:item.markup: help text
COMMENT ON COLUMN "demo_item"."markup" IS E'Formatted text';

-- expand R0 demo:item.enabled: help text
COMMENT ON COLUMN "demo_item"."enabled" IS E'Switched on';

-- expand R0 demo:item.weight: help text
COMMENT ON COLUMN "demo_item"."weight" IS E'Heavier sorts later';

-- expand R0 demo:item.ratio: help text
COMMENT ON COLUMN "demo_item"."ratio" IS E'A fixed-point number';

-- expand R0 demo:item.unit: help text
COMMENT ON COLUMN "demo_item"."unit" IS E'Unit of the amount';

-- expand R0 demo:item.amount: help text
COMMENT ON COLUMN "demo_item"."amount" IS E'Measured in the unit';

-- expand R0 demo:item.due: help text
COMMENT ON COLUMN "demo_item"."due" IS E'A calendar day';

-- expand R0 demo:item.seen_at: help text
COMMENT ON COLUMN "demo_item"."seen_at" IS E'An instant';

-- expand R0 demo:item.state: help text
COMMENT ON COLUMN "demo_item"."state" IS E'One of a few keys';

-- expand R0 demo:item.data: help text
COMMENT ON COLUMN "demo_item"."data" IS E'Free JSON';

-- expand R0 demo:item.attachment: help text
COMMENT ON COLUMN "demo_item"."attachment__file" IS E'A stored file';

-- expand R0 demo:item.group: help text
COMMENT ON COLUMN "demo_item"."group" IS E'Its group, cleared when the group goes';

-- expand R0 demo:item.parent: help text
COMMENT ON COLUMN "demo_item"."parent" IS E'Item it belongs under';

-- expand R0 demo:item.tags: help text
COMMENT ON TABLE "demo_item__tags" IS E'Labels';

-- expand R0 demo:item.total: help text
COMMENT ON COLUMN "demo_item"."total" IS E'Stored compute';

-- expand R0 demo:item.origin: help text
COMMENT ON COLUMN "demo_item"."origin" IS E'Unit it was first measured in';

-- expand R0 demo:item.label: help text
COMMENT ON COLUMN "demo_item"."label" IS E'Extra label from another module';

-- expand R0 demo:unit.code: help text
COMMENT ON COLUMN "demo_unit"."code" IS E'Short code';

-- expand R0 demo:unit.decimals: help text
COMMENT ON COLUMN "demo_unit"."decimals" IS E'Decimals an amount keeps';

-- expand R0 demo:tag.name: help text
COMMENT ON COLUMN "demo_tag"."name" IS E'Tag name';

-- expand R0 demo:tag.order: help text
COMMENT ON COLUMN "demo_tag"."order" IS E'A reserved word as a column name';

-- expand R0 demo:note.item: help text
COMMENT ON COLUMN "demo_note"."item" IS E'The item';

-- expand R0 demo:note.text: help text
COMMENT ON COLUMN "demo_note"."text" IS E'What it says';

-- expand R0 demo:old.code: help text
COMMENT ON COLUMN "demo_old"."code" IS E'Old code';

-- expand R0 demo:old.tag: help text
COMMENT ON COLUMN "demo_old"."tag" IS E'Old tag';

-- expand R0 demo_extra:pin.item: help text
COMMENT ON COLUMN "demo_extra_pin"."item" IS E'Pinned item';

-- expand R0 demo:item.label: new field
ALTER TABLE "demo_item" ADD CONSTRAINT "demo_item__label__ck" CHECK (char_length("label") <= 40) NOT VALID;

-- expand R0 demo:item.unit: new reference
ALTER TABLE "demo_item" ADD CONSTRAINT "demo_item__unit__fk" FOREIGN KEY ("tenant_id", "unit") REFERENCES "demo_unit" ("tenant_id", "id") ON DELETE RESTRICT NOT VALID;

-- expand R0 demo:item.attachment: new file field
ALTER TABLE "demo_item" ADD CONSTRAINT "demo_item__attachment__file__fk" FOREIGN KEY ("tenant_id", "attachment__file") REFERENCES "zn_file" ("tenant_id", "id") ON DELETE RESTRICT NOT VALID;

-- expand R0 demo:item.group: new reference
ALTER TABLE "demo_item" ADD CONSTRAINT "demo_item__group__fk" FOREIGN KEY ("tenant_id", "group") REFERENCES "demo_group" ("tenant_id", "id") ON DELETE SET NULL ("group") NOT VALID;

-- expand R0 demo:item.parent: new reference
ALTER TABLE "demo_item" ADD CONSTRAINT "demo_item__parent__fk" FOREIGN KEY ("tenant_id", "parent") REFERENCES "demo_item" ("tenant_id", "id") ON DELETE CASCADE NOT VALID;

-- expand R0 demo:item.tags: link table
ALTER TABLE "demo_item__tags" ADD CONSTRAINT "demo_item__tags__source__fk" FOREIGN KEY ("tenant_id", "source") REFERENCES "demo_item" ("tenant_id", "id") ON DELETE CASCADE NOT VALID;

-- expand R0 demo:item.tags: link table
ALTER TABLE "demo_item__tags" ADD CONSTRAINT "demo_item__tags__target__fk" FOREIGN KEY ("tenant_id", "target") REFERENCES "demo_tag" ("tenant_id", "id") ON DELETE CASCADE NOT VALID;

-- expand R0 demo:item.origin: new reference
ALTER TABLE "demo_item" ADD CONSTRAINT "demo_item__origin__fk" FOREIGN KEY ("tenant_id", "origin") REFERENCES "demo_unit" ("tenant_id", "id") ON DELETE RESTRICT NOT VALID;

-- expand R0 demo:note.item: new reference
ALTER TABLE "demo_note" ADD CONSTRAINT "demo_note__item__fk" FOREIGN KEY ("tenant_id", "item") REFERENCES "demo_item" ("tenant_id", "id") ON DELETE CASCADE NOT VALID;

-- expand R0 demo:old.tag: new reference
ALTER TABLE "demo_old" ADD CONSTRAINT "demo_old__tag__fk" FOREIGN KEY ("tenant_id", "tag") REFERENCES "demo_tag" ("tenant_id", "id") ON DELETE RESTRICT NOT VALID;

-- expand R0 demo_extra:pin.item: new reference
ALTER TABLE "demo_extra_pin" ADD CONSTRAINT "demo_extra_pin__item__fk" FOREIGN KEY ("tenant_id", "item") REFERENCES "demo_item" ("tenant_id", "id") ON DELETE RESTRICT NOT VALID;

-- expand R0 demo:item.unit: new reference
ALTER TABLE "demo_item" VALIDATE CONSTRAINT "demo_item__unit__fk";

-- expand R0 demo:item.attachment: new file field
ALTER TABLE "demo_item" VALIDATE CONSTRAINT "demo_item__attachment__file__fk";

-- expand R0 demo:item.group: new reference
ALTER TABLE "demo_item" VALIDATE CONSTRAINT "demo_item__group__fk";

-- expand R0 demo:item.parent: new reference
ALTER TABLE "demo_item" VALIDATE CONSTRAINT "demo_item__parent__fk";

-- expand R0 demo:item.tags: link table
ALTER TABLE "demo_item__tags" VALIDATE CONSTRAINT "demo_item__tags__source__fk";

-- expand R0 demo:item.tags: link table
ALTER TABLE "demo_item__tags" VALIDATE CONSTRAINT "demo_item__tags__target__fk";

-- expand R0 demo:item.origin: new reference
ALTER TABLE "demo_item" VALIDATE CONSTRAINT "demo_item__origin__fk";

-- expand R0 demo:item.label: new field
ALTER TABLE "demo_item" VALIDATE CONSTRAINT "demo_item__label__ck";

-- expand R0 demo:note.item: new reference
ALTER TABLE "demo_note" VALIDATE CONSTRAINT "demo_note__item__fk";

-- expand R0 demo:old.tag: new reference
ALTER TABLE "demo_old" VALIDATE CONSTRAINT "demo_old__tag__fk";

-- expand R0 demo_extra:pin.item: new reference
ALTER TABLE "demo_extra_pin" VALIDATE CONSTRAINT "demo_extra_pin__item__fk";

-- expand R0 demo:item.email: new field
CREATE INDEX CONCURRENTLY IF NOT EXISTS "demo_item__email__ix" ON "demo_item" ("tenant_id", "email");

-- expand R0 demo:item.unit: new field
CREATE INDEX CONCURRENTLY IF NOT EXISTS "demo_item__unit__ix" ON "demo_item" ("tenant_id", "unit");

-- expand R0 demo:item.attachment: new field
CREATE INDEX CONCURRENTLY IF NOT EXISTS "demo_item__attachment__file__ix" ON "demo_item" ("tenant_id", "attachment__file");

-- expand R0 demo:item.group: new field
CREATE INDEX CONCURRENTLY IF NOT EXISTS "demo_item__group__ix" ON "demo_item" ("tenant_id", "group");

-- expand R0 demo:item.parent: new field
CREATE INDEX CONCURRENTLY IF NOT EXISTS "demo_item__parent__ix" ON "demo_item" ("tenant_id", "parent");

-- expand R0 demo:item.tags: lookups by target
CREATE INDEX CONCURRENTLY IF NOT EXISTS "demo_item__tags__target__ix" ON "demo_item__tags" ("tenant_id", "target");

-- expand R0 demo:item.origin: new field
CREATE INDEX CONCURRENTLY IF NOT EXISTS "demo_item__origin__ix" ON "demo_item" ("tenant_id", "origin");

-- expand R0 demo:tag.order: new field
CREATE INDEX CONCURRENTLY IF NOT EXISTS "demo_tag__order__ix" ON "demo_tag" ("tenant_id", "order");

-- expand R0 demo:note.item: new field
CREATE INDEX CONCURRENTLY IF NOT EXISTS "demo_note__item__ix" ON "demo_note" ("tenant_id", "item");

-- expand R0 demo:old.tag: new field
CREATE INDEX CONCURRENTLY IF NOT EXISTS "demo_old__tag__ix" ON "demo_old" ("tenant_id", "tag");

-- expand R0 demo_extra:pin.item: new field
CREATE INDEX CONCURRENTLY IF NOT EXISTS "demo_extra_pin__item__ix" ON "demo_extra_pin" ("tenant_id", "item");

-- expand R0 demo:item: new unique constraint
CREATE UNIQUE INDEX CONCURRENTLY IF NOT EXISTS "demo_item__email__uq" ON "demo_item" ("tenant_id", "email");

-- expand R0 demo:unit: new unique constraint
CREATE UNIQUE INDEX CONCURRENTLY IF NOT EXISTS "demo_unit__code__uq" ON "demo_unit" ("tenant_id", "code");
