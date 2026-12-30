SET lock_timeout = '3000ms';

-- expand R0 demo:circle: new model
BEGIN;
CREATE TABLE "demo_circle" (
  "tenant_id" bigint NOT NULL,
  "id" bigint NOT NULL GENERATED ALWAYS AS IDENTITY (SEQUENCE NAME "demo_circle__id__seq" START WITH 1 MAXVALUE 9007199254740991),
  "version" bigint NOT NULL DEFAULT 1,
  "created_at" timestamptz NOT NULL DEFAULT now(),
  "updated_at" timestamptz NOT NULL DEFAULT now(),
  "created_by" bigint,
  "updated_by" bigint,
  "name" text NOT NULL,
  CONSTRAINT "demo_circle__id__pk" PRIMARY KEY ("tenant_id", "id")
);
ALTER TABLE "demo_circle" ENABLE ROW LEVEL SECURITY, FORCE ROW LEVEL SECURITY;
CREATE POLICY "tenant" ON "demo_circle" USING ("tenant_id" = (SELECT NULLIF(current_setting('zn.tenant_id', true), '')::bigint)) WITH CHECK ("tenant_id" = (SELECT NULLIF(current_setting('zn.tenant_id', true), '')::bigint));
GRANT SELECT, INSERT, UPDATE, DELETE ON "demo_circle" TO "zn_app";
GRANT USAGE, SELECT ON SEQUENCE "demo_circle__id__seq" TO "zn_app";
COMMIT;

-- expand R0 demo:entry.members: new link table
BEGIN;
CREATE TABLE "demo_item__members" (
  "tenant_id" bigint NOT NULL,
  "source" bigint NOT NULL,
  "target" bigint NOT NULL,
  CONSTRAINT "demo_item__members__link__pk" PRIMARY KEY ("tenant_id", "source", "target")
);
ALTER TABLE "demo_item__members" ENABLE ROW LEVEL SECURITY, FORCE ROW LEVEL SECURITY;
CREATE POLICY "tenant" ON "demo_item__members" USING ("tenant_id" = (SELECT NULLIF(current_setting('zn.tenant_id', true), '')::bigint)) WITH CHECK ("tenant_id" = (SELECT NULLIF(current_setting('zn.tenant_id', true), '')::bigint));
GRANT SELECT, INSERT, UPDATE, DELETE ON "demo_item__members" TO "zn_app";
COMMIT;

-- expand R0 demo:entry.stars: new field
ALTER TABLE "demo_item" ADD COLUMN "stars" bigint NOT NULL DEFAULT 3;

-- expand R0 demo:entry.owner_tag: new field
ALTER TABLE "demo_item" ADD COLUMN "owner_tag" bigint;

-- expand R0 demo:entry.status: new field
ALTER TABLE "demo_item" ADD COLUMN "status" text DEFAULT E'open';

-- expand R0 demo:entry.remind_at: new field
ALTER TABLE "demo_item" ADD COLUMN "remind_at" timestamptz DEFAULT E'2026-01-05T09:00:00+01:00';

-- expand R0 demo:entry.factor: new field
ALTER TABLE "demo_item" ADD COLUMN "factor" numeric(5, 2) DEFAULT 0;

-- expand R0 demo:entry.title: no longer required
ALTER TABLE "demo_item" ALTER COLUMN "title" DROP NOT NULL;

-- expand R0 demo:entry.weight: default changed
ALTER TABLE "demo_item" ALTER COLUMN "weight" SET DEFAULT 1;

-- expand R0 demo:entry.seen_at: default changed
ALTER TABLE "demo_item" ALTER COLUMN "seen_at" SET DEFAULT E'2026-01-01T00:00:00Z';

-- expand R0 demo:entry.phone: retired required field: new code no longer writes it
ALTER TABLE "demo_item" ALTER COLUMN "phone" DROP NOT NULL;

-- expand R0 demo:group: help text
COMMENT ON TABLE "demo_group" IS E'Groups items; shown as a column';

-- expand R0 demo:circle: help text
COMMENT ON TABLE "demo_circle" IS E'A named set of people';

-- expand R0 demo:entry.summary: help text
COMMENT ON COLUMN "demo_item"."body" IS E'What the entry is about';

-- expand R0 demo:entry.stars: help text
COMMENT ON COLUMN "demo_item"."stars" IS E'From 1 to 5';

-- expand R0 demo:entry.owner_tag: help text
COMMENT ON COLUMN "demo_item"."owner_tag" IS E'Tag of the owning circle';

-- expand R0 demo:entry.members: help text
COMMENT ON TABLE "demo_item__members" IS E'Circles following it';

-- expand R0 demo:entry.status: help text
COMMENT ON COLUMN "demo_item"."status" IS E'Open or closed';

-- expand R0 demo:entry.remind_at: help text
COMMENT ON COLUMN "demo_item"."remind_at" IS E'Next reminder';

-- expand R0 demo:entry.factor: help text
COMMENT ON COLUMN "demo_item"."factor" IS E'A second fixed-point number';

-- expand R0 demo:circle.name: help text
COMMENT ON COLUMN "demo_circle"."name" IS E'Circle name';

-- expand R0 demo:group.name: string max removed
ALTER TABLE "demo_group" DROP CONSTRAINT "demo_group__name__ck";

-- expand R0 demo:entry.title: string max raised
ALTER TABLE "demo_item" DROP CONSTRAINT IF EXISTS "demo_item__title__ck", ADD CONSTRAINT "demo_item__title__ck" CHECK (char_length("title") <= 200) NOT VALID;

-- expand R0 demo:entry.state: enum keys added
ALTER TABLE "demo_item" DROP CONSTRAINT IF EXISTS "demo_item__state__ck", ADD CONSTRAINT "demo_item__state__ck" CHECK ("state" IN (E'draft', E'ready', E'archived')) NOT VALID;

-- expand R0 demo:entry.status: new field
ALTER TABLE "demo_item" ADD CONSTRAINT "demo_item__status__ck" CHECK ("status" IN (E'open', E'closed')) NOT VALID;

-- expand R0 demo:entry.parent: on_delete changed
ALTER TABLE "demo_item" DROP CONSTRAINT IF EXISTS "demo_item__parent__fk", ADD CONSTRAINT "demo_item__parent__fk" FOREIGN KEY ("tenant_id", "parent") REFERENCES "demo_item" ("tenant_id", "id") ON DELETE RESTRICT NOT VALID;

-- expand R0 demo:entry.owner_tag: new reference
ALTER TABLE "demo_item" ADD CONSTRAINT "demo_item__owner_tag__fk" FOREIGN KEY ("tenant_id", "owner_tag") REFERENCES "demo_tag" ("tenant_id", "id") ON DELETE SET NULL ("owner_tag") NOT VALID;

-- expand R0 demo:entry.members: link table
ALTER TABLE "demo_item__members" ADD CONSTRAINT "demo_item__members__source__fk" FOREIGN KEY ("tenant_id", "source") REFERENCES "demo_item" ("tenant_id", "id") ON DELETE CASCADE NOT VALID;

-- expand R0 demo:entry.members: link table
ALTER TABLE "demo_item__members" ADD CONSTRAINT "demo_item__members__target__fk" FOREIGN KEY ("tenant_id", "target") REFERENCES "demo_circle" ("tenant_id", "id") ON DELETE CASCADE NOT VALID;

-- expand R1 demo:entry.title: string max raised
ALTER TABLE "demo_item" VALIDATE CONSTRAINT "demo_item__title__ck";

-- expand R1 demo:entry.state: enum keys added
ALTER TABLE "demo_item" VALIDATE CONSTRAINT "demo_item__state__ck";

-- expand R1 demo:entry.parent: on_delete changed
ALTER TABLE "demo_item" VALIDATE CONSTRAINT "demo_item__parent__fk";

-- expand R1 demo:entry.owner_tag: new reference
ALTER TABLE "demo_item" VALIDATE CONSTRAINT "demo_item__owner_tag__fk";

-- expand R0 demo:entry.members: link table
ALTER TABLE "demo_item__members" VALIDATE CONSTRAINT "demo_item__members__source__fk";

-- expand R0 demo:entry.members: link table
ALTER TABLE "demo_item__members" VALIDATE CONSTRAINT "demo_item__members__target__fk";

-- expand R1 demo:entry.status: new field
ALTER TABLE "demo_item" VALIDATE CONSTRAINT "demo_item__status__ck";

-- expand R1 demo:entry.stars: new field
CREATE INDEX CONCURRENTLY IF NOT EXISTS "demo_item__stars__ix" ON "demo_item" ("tenant_id", "stars");

-- expand R1 demo:entry.owner_tag: new field
CREATE INDEX CONCURRENTLY IF NOT EXISTS "demo_item__owner_tag__ix" ON "demo_item" ("tenant_id", "owner_tag");

-- expand R0 demo:entry.members: lookups by target
CREATE INDEX CONCURRENTLY IF NOT EXISTS "demo_item__members__target__ix" ON "demo_item__members" ("tenant_id", "target");

-- expand R1 demo:entry: new unique constraint
CREATE UNIQUE INDEX CONCURRENTLY IF NOT EXISTS "demo_item__title_state__uq" ON "demo_item" ("tenant_id", "title", "state");
