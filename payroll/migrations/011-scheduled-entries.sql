-- A scheduled share comes from monthly wages, not a single input row.
-- Existing entries keep their original contribution IDs and foreign keys.
ALTER TABLE people_payroll_calculation_entries
    ALTER COLUMN contribution_id DROP NOT NULL,
    ADD COLUMN statutory_code text,
    ADD CONSTRAINT payroll_entry_source CHECK (
        (contribution_id IS NOT NULL AND statutory_code IS NULL) OR
        (contribution_id IS NULL AND statutory_code IS NOT NULL
         AND statutory_code <> '' AND direction IN ('deduction', 'employer'))
    ),
    ADD UNIQUE (tenant_id, company_id, run_id, employee_id, statutory_code, direction);
