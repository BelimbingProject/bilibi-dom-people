ALTER TABLE people_payroll_contributions ADD COLUMN paid_time_spans jsonb
    CHECK (jsonb_typeof(paid_time_spans) = 'array' AND direction = 'earning');
