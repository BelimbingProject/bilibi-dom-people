-- Per-employee pay rates: one pay item's rate for one employee over an
-- inclusive interval. A run freezes the versions effective in its period, so
-- a later rate never rewrites an earlier run.
CREATE TABLE people_payroll_employee_rates (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  created_by_actor_id bigint NOT NULL,
  employee_id bigint NOT NULL,
  item_id bigint NOT NULL,
  rate numeric(20,6) NOT NULL,
  effective_from date NOT NULL,
  effective_to date,
  inserted_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  UNIQUE (tenant_id, company_id, id),
  CONSTRAINT people_payroll_employee_rates_rate_check
    CHECK (rate >= 0 AND rate < 100000000000000),
  CONSTRAINT people_payroll_employee_rates_dates_check
    CHECK (effective_to IS NULL OR effective_to >= effective_from),
  CONSTRAINT people_payroll_employee_rates_company_fk
    FOREIGN KEY (tenant_id, company_id) REFERENCES companies (tenant_id, id),
  CONSTRAINT people_payroll_employee_rates_item_fk
    FOREIGN KEY (tenant_id, company_id, item_id)
    REFERENCES people_payroll_items (tenant_id, company_id, id) ON DELETE RESTRICT,
  CONSTRAINT people_payroll_employee_rates_employee_fk
    FOREIGN KEY (employee_id, company_id)
    REFERENCES people_workforce_employments (id, company_id) ON DELETE RESTRICT
);

CREATE INDEX people_payroll_employee_rates_lookup
  ON people_payroll_employee_rates (tenant_id, company_id, employee_id, item_id, effective_from);

-- A rate version is append-only except for closing it: a later version
-- supersedes an open-ended one by setting its end date, and nothing else.
CREATE FUNCTION people_payroll_guard_employee_rate() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF TG_OP = 'DELETE' THEN
    RAISE EXCEPTION 'employee rate records cannot be deleted' USING ERRCODE = '23514';
  END IF;
  IF OLD.effective_to IS NOT NULL
     OR NEW.effective_to IS NULL
     OR (to_jsonb(NEW) - 'effective_to' - 'updated_at') IS DISTINCT FROM
        (to_jsonb(OLD) - 'effective_to' - 'updated_at') THEN
    RAISE EXCEPTION 'only closing an employee rate is permitted' USING ERRCODE = '23514';
  END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER people_payroll_employee_rates_guard
  BEFORE UPDATE OR DELETE ON people_payroll_employee_rates
  FOR EACH ROW EXECUTE FUNCTION people_payroll_guard_employee_rate();
