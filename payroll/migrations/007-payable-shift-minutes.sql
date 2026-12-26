ALTER TABLE people_payroll_contributions
    DROP CONSTRAINT people_payroll_contributions_check,
    ADD CONSTRAINT people_payroll_hourly_minutes_check
    CHECK (hourly_minutes > 0 AND direction = 'earning'
           AND units = round(hourly_minutes::numeric / 60, 6));
