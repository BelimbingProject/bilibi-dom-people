ALTER TABLE people_claim_submissions
  ADD COLUMN reimbursed_by_name text,
  ADD COLUMN self_paid boolean,
  ADD CONSTRAINT people_claim_submissions_payment_attribution_check CHECK (
    (reimbursed_by_name IS NULL AND self_paid IS NULL)
    OR (status = 'reimbursed' AND reimbursed_by_name IS NOT NULL AND self_paid IS NOT NULL)
  );
