-- Attendance 006: optional Base Workflow approvals for missed-punch adjustments
-- and one-step direct recording when no company rule is published.

ALTER TABLE people_attendance_corrections
  ADD COLUMN decided_by_name varchar(200),
  ADD COLUMN approval_request bigint,
  ADD COLUMN approval_pending boolean NOT NULL DEFAULT false,
  ADD COLUMN approval_round bigint NOT NULL DEFAULT 0;

ALTER TABLE people_attendance_corrections
  DROP CONSTRAINT people_attendance_corrections_state_check,
  ADD CONSTRAINT people_attendance_corrections_state_check CHECK (
    event_type IN ('in', 'out')
    AND status IN ('pending', 'recorded', 'approved', 'rejected', 'cancelled')
    AND (status = 'pending') = (decided_at IS NULL)
    AND (status = 'pending') = (decided_by_user_id IS NULL)
    AND (status IN ('recorded', 'approved')) = (applied_clock_event_id IS NOT NULL)
    AND (NOT approval_pending OR (status = 'pending' AND approval_request IS NOT NULL AND approval_round >= 1))
    AND (status <> 'recorded' OR (
      approval_request IS NULL
      AND NOT approval_pending
      AND approval_round = 0
      AND decided_by_user_id = requested_by_user_id
    ))
    AND (status NOT IN ('approved', 'rejected') OR decided_by_user_id IS DISTINCT FROM requested_by_user_id)
  );

CREATE INDEX people_attendance_corrections_approval_request_idx
  ON people_attendance_corrections (tenant_id, approval_request)
  WHERE approval_request IS NOT NULL;
