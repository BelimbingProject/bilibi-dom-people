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
  inserted_at timestamp NOT NULL DEFAULT (now() AT TIME ZONE 'UTC'),
  updated_at timestamp NOT NULL DEFAULT (now() AT TIME ZONE 'UTC'),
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
