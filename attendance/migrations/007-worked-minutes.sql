-- The old projection already checked shift lengths and the in/out sequence.
-- Keep those historical decisions. Only check breaks and replace raw spans.
-- Each shift and each paired break contributes two punches, so work starts
-- at odd positions and stops at even ones, in either break convention.
WITH punches AS (
    SELECT d.id, d.status, f.event_type,
           row_number() OVER day_order % 2 = 1 AS starts_work,
           lag(f.event_type) OVER day_order AS previous,
           extract(epoch FROM lead(f.occurred_at) OVER day_order - f.occurred_at) AS seconds
    FROM people_attendance_daily_summaries d
    JOIN people_attendance_clock_facts f
      ON (f.tenant_id, f.company_id, f.day_id) = (d.tenant_id, d.company_id, d.id)
    WHERE d.status IN ('ready_for_review', 'in_progress')
    WINDOW day_order AS (PARTITION BY d.id ORDER BY f.occurred_at, f.id)
), totals AS MATERIALIZED (
    SELECT id, status,
           bool_and(CASE event_type
               WHEN 'in' THEN starts_work AND (previous IS NULL OR previous = 'out')
               WHEN 'out' THEN NOT starts_work
               WHEN 'break_in' THEN NOT starts_work OR previous IS NOT DISTINCT FROM 'break_out'
               WHEN 'break_out' THEN NOT starts_work OR previous IS NOT DISTINCT FROM 'break_in'
           END) AS valid,
           sum(seconds) FILTER (WHERE starts_work) AS worked
    FROM punches
    GROUP BY id, status
), corrected AS (
    SELECT id,
           CASE WHEN valid AND (status = 'in_progress' OR worked > 0)
                THEN status ELSE 'exception_pending' END AS status,
           CASE WHEN valid AND status = 'ready_for_review'
                THEN trunc(worked / 60)::integer ELSE 0 END AS minutes
    FROM totals
)
UPDATE people_attendance_daily_summaries d
SET status = c.status, worked_minutes = c.minutes, updated_at = now()
FROM corrected c
WHERE d.id = c.id AND (d.status, d.worked_minutes) IS DISTINCT FROM (c.status, c.minutes);
