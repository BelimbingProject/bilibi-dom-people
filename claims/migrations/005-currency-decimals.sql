-- A claim amount takes its currency's decimals (ADR 48): yen none, dinar
-- three. numeric(14, 2) could not hold them. Unconstrained numeric keeps every
-- stored value and its digits; the checks keep the old bound of twelve integer
-- digits and allow no currency more than four decimals.
ALTER TABLE people_claim_policy_versions
  ALTER COLUMN per_claim_limit TYPE numeric,
  ALTER COLUMN monthly_limit TYPE numeric,
  ALTER COLUMN yearly_limit TYPE numeric,
  ALTER COLUMN receipt_threshold TYPE numeric,
  ADD CONSTRAINT people_claim_policy_versions_digits_check
    CHECK ((per_claim_limit IS NULL OR (per_claim_limit < 1000000000000 AND scale(per_claim_limit) <= 4)) AND
           (monthly_limit IS NULL OR (monthly_limit < 1000000000000 AND scale(monthly_limit) <= 4)) AND
           (yearly_limit IS NULL OR (yearly_limit < 1000000000000 AND scale(yearly_limit) <= 4)) AND
           (receipt_threshold IS NULL OR (receipt_threshold < 1000000000000 AND scale(receipt_threshold) <= 4)));

ALTER TABLE people_claim_submissions
  ALTER COLUMN amount TYPE numeric,
  ALTER COLUMN approved_amount TYPE numeric,
  ADD CONSTRAINT people_claim_submissions_digits_check
    CHECK (amount < 1000000000000 AND scale(amount) <= 4 AND
           (approved_amount IS NULL OR (approved_amount < 1000000000000 AND scale(approved_amount) <= 4)));

ALTER TABLE people_claim_handoff_batches
  ALTER COLUMN total_amount TYPE numeric,
  ADD CONSTRAINT people_claim_handoff_batches_digits_check
    CHECK (total_amount < 1000000000000 AND scale(total_amount) <= 4);
