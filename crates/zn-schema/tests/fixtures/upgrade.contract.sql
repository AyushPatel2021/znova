SET lock_timeout = '2000ms';

-- contract R0 demo:entry.due: default removed
ALTER TABLE "demo_item" ALTER COLUMN "due" DROP DEFAULT;

-- contract R0 demo:old.tag: retired reference
ALTER TABLE "demo_old" DROP CONSTRAINT "demo_old__tag__fk";

-- contract R0 demo:entry.origin: retired reference
ALTER TABLE "demo_item" DROP CONSTRAINT "demo_item__origin__fk";

-- contract R1 demo:entry.email: index turned off
DROP INDEX CONCURRENTLY IF EXISTS "demo_item__email__ix";

-- contract R1 demo:entry: unique constraint removed
DROP INDEX CONCURRENTLY IF EXISTS "demo_item__email__uq";
