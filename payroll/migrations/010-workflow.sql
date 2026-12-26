-- Keep all historical decisions, including their original authors and reasons.
SELECT base_workflow_install_approval_policy(
    tenant_id, company_id, 'people.payroll.run', 'people.payroll.approve',
    'Preserve independent payroll approval on upgrade', true
) FROM (SELECT DISTINCT tenant_id, company_id FROM people_payroll_decisions WHERE outcome='approved') AS prior;

ALTER TABLE people_payroll_decisions
    ADD COLUMN actor_name text,
    DROP CONSTRAINT people_payroll_decisions_outcome_check,
    ADD CHECK (outcome IN ('approved','rejected','finished')),
    DROP CONSTRAINT people_payroll_decisions_reason_check,
    ADD CHECK (outcome <> 'rejected' OR length(btrim(reason)) > 0);

-- Only Workflow linkage can change after calculation. A recalled request keeps
-- its ID for the next submission, which uses a fresh revision.
ALTER TABLE people_payroll_calculations
    ADD COLUMN approval_request bigint,
    ADD COLUMN approval_pending boolean NOT NULL DEFAULT false,
    ADD COLUMN approval_round bigint NOT NULL DEFAULT 1,
    ADD CHECK (NOT approval_pending OR approval_request IS NOT NULL);

DROP TRIGGER people_payroll_calculations_immutable ON people_payroll_calculations;
CREATE TRIGGER people_payroll_calculations_immutable BEFORE DELETE OR UPDATE OF
    id,tenant_id,company_id,run_id,created_by_actor_id,inserted_at,updated_at,snapshot,digest
    ON people_payroll_calculations FOR EACH ROW EXECUTE FUNCTION people_payroll_immutable();

CREATE OR REPLACE FUNCTION people_payroll_output_stage() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE r people_payroll_setup_snapshots%ROWTYPE;
DECLARE c people_payroll_calculations%ROWTYPE;
BEGIN
    SELECT * INTO r FROM people_payroll_setup_snapshots
      WHERE tenant_id=NEW.tenant_id AND company_id=NEW.company_id AND id=NEW.run_id FOR UPDATE;
    IF r.id IS NULL THEN
        RAISE EXCEPTION 'payroll output scope mismatch' USING ERRCODE='23514';
    END IF;
    SELECT * INTO c FROM people_payroll_calculations
      WHERE tenant_id=NEW.tenant_id AND company_id=NEW.company_id AND run_id=NEW.run_id;
    IF TG_TABLE_NAME IN ('people_payroll_contributions','people_payroll_calculation_entries') AND c.id IS NOT NULL THEN
        RAISE EXCEPTION 'payroll calculation is frozen' USING ERRCODE='23514';
    END IF;
    IF TG_TABLE_NAME IN ('people_payroll_calculations','people_payroll_calculation_entries') AND r.locked_at IS NULL THEN
        RAISE EXCEPTION 'payroll setup must be locked' USING ERRCODE='23514';
    END IF;
    IF TG_TABLE_NAME='people_payroll_decisions' THEN
        IF c.id IS NULL OR (NEW.outcome = 'finished' AND c.approval_pending) OR
          (NEW.outcome <> 'finished' AND (NEW.created_by_actor_id IN (r.created_by_actor_id,r.locked_by_actor_id,c.created_by_actor_id) OR
          EXISTS (SELECT 1 FROM people_payroll_contributions WHERE tenant_id=NEW.tenant_id AND company_id=NEW.company_id AND run_id=NEW.run_id AND created_by_actor_id=NEW.created_by_actor_id))) THEN
            RAISE EXCEPTION 'payroll independent decision required' USING ERRCODE='23514';
        END IF;
    END IF;
    IF TG_TABLE_NAME='people_payroll_documents' AND NOT EXISTS (
      SELECT 1 FROM people_payroll_decisions WHERE tenant_id=NEW.tenant_id AND company_id=NEW.company_id AND run_id=NEW.run_id AND outcome IN ('approved','finished')) THEN
        RAISE EXCEPTION 'payroll approval required' USING ERRCODE='23514';
    END IF;
    RETURN NEW;
END $$;
