-- Split shifts were once measured from the first clock-in to the last
-- clock-out, so a normal split day could be saved as an exception. 007 kept
-- every exception, and hours into pay still refuses those days. Judge each
-- shift of a split day on its own, as a new punch does. The limit in force
-- when the punches were recorded was not saved, so use the company's limit.
-- A day with one shift measures the same both ways and keeps its decision.
WITH punches AS (
    SELECT d.id, d.tenant_id, d.company_id, f.event_type, f.occurred_at,
           count(*) FILTER (WHERE f.event_type = 'in') OVER day_order AS shift,
           row_number() OVER day_order % 2 = 1 AS starts_work,
           lag(f.event_type) OVER day_order AS previous,
           lead(f.event_type) OVER day_order AS following,
           extract(epoch FROM lead(f.occurred_at) OVER day_order - f.occurred_at) AS seconds
    FROM people_attendance_daily_summaries d
    JOIN people_attendance_clock_facts f
      ON (f.tenant_id, f.company_id, f.day_id) = (d.tenant_id, d.company_id, d.id)
    WHERE d.status = 'exception_pending'
    WINDOW day_order AS (PARTITION BY d.id ORDER BY f.occurred_at, f.id)
), shifts AS (
    SELECT id, tenant_id, company_id,
           bool_and((following IS NOT NULL OR event_type = 'out') AND CASE event_type
               WHEN 'in' THEN starts_work AND (previous IS NULL OR previous = 'out')
               WHEN 'out' THEN NOT starts_work
               WHEN 'break_in' THEN NOT starts_work OR previous IS NOT DISTINCT FROM 'break_out'
               WHEN 'break_out' THEN NOT starts_work OR previous IS NOT DISTINCT FROM 'break_in'
           END) AS valid,
           extract(epoch FROM max(occurred_at) - min(occurred_at)) AS length,
           sum(seconds) FILTER (WHERE starts_work) AS worked
    FROM punches
    GROUP BY id, tenant_id, company_id, shift
), split_days AS (
    SELECT d.id, trunc(sum(d.worked) / 60)::integer AS minutes
    FROM shifts d
    LEFT JOIN base_settings s
      ON s.key = 'people.attendance.max_shift_hours' AND s.tenant_id = d.tenant_id
     AND s.scope_type = 'company' AND s.scope_id = d.company_id
    GROUP BY d.id
    HAVING count(*) > 1 AND sum(d.worked) > 0
       AND bool_and(d.valid AND d.length > 0
           AND d.length <= coalesce((s.value #>> '{}')::integer, 16) * 3600)
)
UPDATE people_attendance_daily_summaries d
SET status = 'ready_for_review', worked_minutes = c.minutes, updated_at = now()
FROM split_days c
WHERE d.id = c.id;
