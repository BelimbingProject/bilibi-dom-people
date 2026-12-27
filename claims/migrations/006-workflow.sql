-- Claims 006: optional Base Workflow approvals for expense claims and one-step
-- direct approval when no company rule is published.

ALTER TABLE people_claim_submissions
  ADD COLUMN decided_by_name text,
  ADD COLUMN approval_request bigint,
  ADD COLUMN approval_pending boolean NOT NULL DEFAULT false,
  ADD COLUMN approval_round bigint NOT NULL DEFAULT 0,
  ADD CONSTRAINT people_claim_submissions_workflow_check CHECK (
    approval_round >= 0
    AND (NOT approval_pending OR (status = 'submitted' AND approval_request IS NOT NULL AND approval_round >= 1))
    AND (approval_request IS NULL OR approval_round >= 1)
    AND (approval_round = 0 OR status NOT IN ('approved', 'rejected', 'reimbursed') OR decided_by_actor_id IS DISTINCT FROM submitted_by_actor_id)
  );

CREATE INDEX people_claim_submissions_approval_request_idx
  ON people_claim_submissions (tenant_id, approval_request)
  WHERE approval_request IS NOT NULL;
