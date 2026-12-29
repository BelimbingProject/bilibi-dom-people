-- All counted dates can become holidays after submission. Keep the request
-- and its original slots for audit and idempotent retries, even at zero cost.
ALTER TABLE people_leave_applications
    DROP CONSTRAINT people_leave_applications_quantity_positive,
    ADD CONSTRAINT people_leave_applications_quantity_nonnegative CHECK (quantity >= 0);

CREATE INDEX people_leave_upcoming_dates
    ON people_leave_application_dates (tenant_id, company_id, on_date, request_id)
    WHERE active;
