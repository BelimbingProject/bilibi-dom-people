ALTER TABLE people_payroll_calculations
    ADD COLUMN legacy_review_required boolean NOT NULL DEFAULT false;

UPDATE people_payroll_calculations c
SET legacy_review_required = true
WHERE c.approval_request IS NULL
  AND NOT EXISTS (
      SELECT 1 FROM people_payroll_decisions d
      WHERE d.tenant_id = c.tenant_id AND d.company_id = c.company_id AND d.run_id = c.run_id
  );

SELECT base_workflow_install_approval_policy(
    tenant_id, company_id, 'people.payroll.run', 'people.payroll.approve',
    'Preserve independent payroll approval on upgrade', true
) FROM (
    SELECT DISTINCT c.tenant_id, c.company_id
    FROM people_payroll_calculations c
    WHERE c.legacy_review_required
      AND NOT EXISTS (
          SELECT 1 FROM people_payroll_calculations reviewed
          WHERE reviewed.tenant_id = c.tenant_id AND reviewed.company_id = c.company_id
            AND reviewed.approval_request IS NOT NULL
      )
      AND NOT EXISTS (
          SELECT 1 FROM people_payroll_decisions d
          WHERE d.tenant_id = c.tenant_id AND d.company_id = c.company_id
            AND d.outcome = 'approved'
      )
) AS undecided;
