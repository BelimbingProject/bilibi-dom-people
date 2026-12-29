-- Preserve the schedule visible at upgrade. A pending draft can point at a
-- different template, or at no template at all.
ALTER TABLE people_attendance_roster_entries
    ADD COLUMN published_shift jsonb,
    ADD COLUMN published_timezone text;

UPDATE people_attendance_roster_entries e
SET published_shift = to_jsonb(t) - ARRAY['tenant_id','company_id','inserted_at','updated_at'],
    published_timezone = coalesce(
        (SELECT s.value #>> '{}' FROM base_settings s
         WHERE s.key = 'people.attendance.timezone' AND s.tenant_id = e.tenant_id
           AND s.scope_type = 'company' AND s.scope_id = e.company_id),
        base_company_zone(e.tenant_id, e.company_id))
FROM people_attendance_shift_definitions t
WHERE (t.tenant_id, t.company_id, t.id) =
      (e.tenant_id, e.company_id, e.published_shift_template_id);

ALTER TABLE people_attendance_roster_entries
    ADD CONSTRAINT people_attendance_published_schedule_check CHECK (
        (published_shift_template_id IS NULL AND published_shift IS NULL AND published_timezone IS NULL)
        OR (published_shift_template_id IS NOT NULL AND published_shift IS NOT NULL
            AND published_shift->'id' IS NOT DISTINCT FROM to_jsonb(published_shift_template_id)
            AND published_timezone IS NOT NULL)
    );
