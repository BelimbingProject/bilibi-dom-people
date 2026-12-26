-- Both on a fresh install and on sites already through 008, enforce these
-- checks only for time earnings. A manual deduction has no time information.
ALTER TABLE people_payroll_contributions
    DROP CONSTRAINT people_payroll_hourly_minutes_check,
    DROP CONSTRAINT people_payroll_contributions_check;

DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM pg_attribute WHERE attrelid='people_payroll_contributions'::regclass
               AND attname='original_direction' AND NOT attisdropped) THEN
        ALTER TABLE people_payroll_contributions DROP COLUMN direction;
        ALTER TABLE people_payroll_contributions RENAME COLUMN original_direction TO direction;
    END IF;
END $$;

ALTER TABLE people_payroll_contributions
    ADD CONSTRAINT people_payroll_hourly_minutes_check CHECK (
        hourly_minutes IS NULL OR (hourly_minutes > 0 AND direction = 'earning'
        AND units = round(hourly_minutes::numeric / 60, 6))),
    ADD CONSTRAINT people_payroll_paid_time_spans_check CHECK (
        paid_time_spans IS NULL OR (jsonb_typeof(paid_time_spans) = 'array' AND direction = 'earning'));
