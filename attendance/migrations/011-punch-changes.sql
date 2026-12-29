-- Corrections to another employee's punches. A wrong punch is never deleted
-- or rewritten: it stays in people_attendance_clock_facts, marked with the
-- change that removed it, and no day, shift or payroll read counts it again.
CREATE TABLE people_attendance_punch_changes (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  day_id bigint NOT NULL REFERENCES people_attendance_daily_summaries (id) ON DELETE RESTRICT,
  request_key varchar(160) NOT NULL,
  reason varchar(500) NOT NULL,
  actor_user_id bigint NOT NULL,
  actor_name varchar(255) NOT NULL,
  inserted_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT people_attendance_punch_changes_company_key_unique UNIQUE (company_id, request_key),
  CONSTRAINT people_attendance_punch_changes_company_fk
    FOREIGN KEY (tenant_id, company_id) REFERENCES companies (tenant_id, id)
);

ALTER TABLE people_attendance_clock_facts
  ADD COLUMN added_by_change_id bigint REFERENCES people_attendance_punch_changes (id) ON DELETE RESTRICT,
  ADD COLUMN removed_by_change_id bigint REFERENCES people_attendance_punch_changes (id) ON DELETE RESTRICT;
