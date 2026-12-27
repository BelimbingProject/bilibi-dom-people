-- Direct entries are inserted approved. A claim that started out pending,
-- including one submitted before Workflow, needs an independent decision.
CREATE FUNCTION people_claims_require_independent_decision() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF OLD.status = 'submitted' AND NEW.decided_by_actor_id = OLD.submitted_by_actor_id THEN
    RAISE EXCEPTION 'A submitted claim needs an independent decision' USING ERRCODE = '23514';
  END IF;
  RETURN NEW;
END;
$$;

CREATE TRIGGER people_claims_independent_decision
BEFORE UPDATE ON people_claim_submissions
FOR EACH ROW EXECUTE FUNCTION people_claims_require_independent_decision();
