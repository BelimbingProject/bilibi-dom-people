-- Keep historical leave decisions and install an equivalent one-step
-- independent rule for every company that already used leave approval or has
-- an undecided pre-upgrade request. Rejection continues to require a reason
-- through Workflow; approval keeps its optional reason.
SELECT base_workflow_install_approval_policy(
    tenant_id, company_id, 'people.leave.request', 'people.leave.requests.approve',
    'Preserve independent leave approval on upgrade', false
) FROM (
    SELECT DISTINCT tenant_id, company_id
    FROM people_leave_applications
    WHERE status IN ('pending', 'approved', 'rejected')
) AS prior;

ALTER TABLE people_leave_applications
    ADD COLUMN approval_request bigint,
    ADD COLUMN approval_pending boolean NOT NULL DEFAULT false,
    ADD COLUMN approval_round bigint NOT NULL DEFAULT 1,
    ADD COLUMN legacy_review_required boolean NOT NULL DEFAULT false,
    ADD COLUMN decided_by_name text,
    DROP CONSTRAINT people_leave_applications_status,
    ADD CONSTRAINT people_leave_applications_status
        CHECK (status IN ('pending', 'booked', 'approved', 'rejected', 'cancelled')),
    ADD CONSTRAINT people_leave_applications_workflow_pending
        CHECK (NOT approval_pending OR (status = 'pending' AND approval_request IS NOT NULL));

UPDATE people_leave_applications
SET legacy_review_required = true
WHERE status = 'pending' AND approval_request IS NULL;

CREATE OR REPLACE FUNCTION people_leave_applications_stage() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'INSERT'
       OR OLD.status IS DISTINCT FROM NEW.status
       OR OLD.approval_pending IS DISTINCT FROM NEW.approval_pending THEN
        IF NEW.status = 'booked' THEN
            IF NEW.approval_pending
               OR NEW.approval_request IS NOT NULL
               OR NEW.legacy_review_required
               OR NEW.decided_by_user_id IS DISTINCT FROM NEW.requested_by_user_id
               OR NEW.decided_at IS NULL THEN
                RAISE EXCEPTION 'leave direct booking cannot bypass a pending review'
                    USING ERRCODE = '23514';
            END IF;
        ELSIF NEW.status IN ('approved', 'rejected') THEN
            IF NEW.approval_pending
               OR NEW.decided_by_user_id IS NULL
               OR NEW.decided_by_user_id = NEW.requested_by_user_id
               OR NEW.decided_at IS NULL THEN
                RAISE EXCEPTION 'leave independent decision required'
                    USING ERRCODE = '23514';
            END IF;
            IF NEW.status = 'rejected'
               AND length(btrim(coalesce(NEW.decision_note, ''))) = 0 THEN
                RAISE EXCEPTION 'leave rejection reason required'
                    USING ERRCODE = '23514';
            END IF;
        ELSIF NEW.status = 'pending' AND NEW.decided_by_user_id IS NOT NULL THEN
            RAISE EXCEPTION 'pending leave request cannot carry a decision actor'
                USING ERRCODE = '23514';
        ELSIF NEW.status = 'cancelled' AND NEW.approval_pending THEN
            RAISE EXCEPTION 'cancelled leave request cannot stay approval_pending'
                USING ERRCODE = '23514';
        END IF;
    END IF;
    RETURN NEW;
END $$;

CREATE TRIGGER people_leave_applications_stage
BEFORE INSERT OR UPDATE ON people_leave_applications
FOR EACH ROW EXECUTE FUNCTION people_leave_applications_stage();
