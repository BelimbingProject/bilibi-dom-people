-- Hours displayed to six places cannot price one minute exactly.
-- Manual contributions and daily pay keep using their original units.
ALTER TABLE people_payroll_contributions ADD COLUMN hourly_minutes integer
    CHECK (hourly_minutes BETWEEN 1 AND 1440 AND direction = 'earning'
           AND units = round(hourly_minutes::numeric / 60, 6));
