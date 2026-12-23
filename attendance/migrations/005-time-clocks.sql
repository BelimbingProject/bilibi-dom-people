-- Time clocks: the devices a company lets send punches. A clock is switched
-- off, never deleted, so the facts it recorded keep naming it. `secret` is
-- the sealed connection secret (Base Settings `seal_owned`), never plaintext.
CREATE TABLE people_attendance_time_clocks (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  name varchar(120) NOT NULL,
  clocking_location_id bigint REFERENCES people_attendance_clocking_locations (id) ON DELETE RESTRICT,
  enabled boolean NOT NULL DEFAULT true,
  secret jsonb NOT NULL,
  last_refused_at timestamptz,
  last_refusal text,
  inserted_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT people_attendance_time_clocks_company_name_unique UNIQUE (company_id, name),
  CONSTRAINT people_attendance_time_clocks_refusal_check
    CHECK ((last_refused_at IS NULL) = (last_refusal IS NULL)),
  CONSTRAINT people_attendance_time_clocks_company_fk
    FOREIGN KEY (tenant_id, company_id) REFERENCES companies (tenant_id, id)
);

CREATE INDEX people_attendance_time_clocks_company_index
  ON people_attendance_time_clocks (tenant_id, company_id);

-- The clock that sent a fact and the employee number it sent, which tells a
-- repeat after a renumbering; both empty for every other source.
ALTER TABLE people_attendance_clock_facts
  ADD COLUMN time_clock_id bigint REFERENCES people_attendance_time_clocks (id) ON DELETE RESTRICT,
  ADD COLUMN time_clock_employee_number varchar(255);

CREATE INDEX people_attendance_clock_facts_time_clock_index
  ON people_attendance_clock_facts (time_clock_id, inserted_at DESC)
  WHERE time_clock_id IS NOT NULL;
