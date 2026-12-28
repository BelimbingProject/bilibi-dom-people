-- Preserve the day already published to Finance, including unpaid claims.
-- Backfilling that fact must not invalidate outstanding watcher revisions.
ALTER TABLE people_claim_submissions ADD COLUMN approval_date date;
ALTER TABLE people_claim_submissions DISABLE TRIGGER zz_rule_revision;
UPDATE people_claim_submissions SET approval_date = decided_at::date
WHERE status IN ('approved', 'reimbursed');
ALTER TABLE people_claim_submissions ENABLE TRIGGER zz_rule_revision;
ALTER TABLE people_claim_submissions ADD CONSTRAINT people_claim_approval_date_check
  CHECK ((approval_date IS NOT NULL) = (status IN ('approved', 'reimbursed')));

-- Both direct entries and workflow decisions store decided_at as UTC without a zone.
CREATE FUNCTION people_claims_set_approval_date() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  NEW.approval_date := (NEW.decided_at AT TIME ZONE 'UTC'
    AT TIME ZONE base_company_zone(NEW.tenant_id, NEW.company_id))::date;
  RETURN NEW;
END;
$$;

CREATE TRIGGER people_claims_set_approval_date
BEFORE INSERT OR UPDATE OF status ON people_claim_submissions
FOR EACH ROW WHEN (NEW.status = 'approved' AND NEW.approval_date IS NULL)
EXECUTE FUNCTION people_claims_set_approval_date();
