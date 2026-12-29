//! Correcting a day's punches, and projecting a day from those that count.
use super::*;

/// Projects a day again from the punches that still count.
pub(super) async fn reproject(
    sql: &tokio_postgres::Transaction<'_>,
    day: &DayRow,
    max_shift_hours: i64,
) -> std::result::Result<Change, Error> {
    let events = sql
        .query(
            &format!("SELECT {EVENT_COLUMNS} FROM people_attendance_clock_facts WHERE day_id = $1 AND removed_by_change_id IS NULL ORDER BY occurred_at, id"),
            &[&day.id],
        )
        .await?
        .iter()
        .map(read_event)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let (status, first_in_at, last_out_at, worked_minutes) = project(&events, max_shift_hours);
    let row = sql
        .query_one(
            &format!("UPDATE people_attendance_daily_summaries SET status = $2, first_in_at = $3::text::timestamptz, last_out_at = $4::text::timestamptz, worked_minutes = $5, updated_at = now() WHERE id = $1 RETURNING {DAY_COLUMNS}"),
            &[
                &day.id,
                &status.as_str(),
                &first_in_at.map(|at| at.to_string()),
                &last_out_at.map(|at| at.to_string()),
                &worked_minutes,
            ],
        )
        .await?;
    Ok(Change {
        kind: "people_attendance_daily_summary".into(),
        id: day.id,
        old: day.audit_values(),
        new: read_day(&row)?.audit_values(),
    })
}

/// One reviewed correction of a day's punches, already proved by the caller
/// under the company lock. At least one of `remove` and `add` is set.
pub(crate) struct Correction<'a> {
    pub company_id: i64,
    pub employee_id: i64,
    pub date: Date,
    pub remove: Option<i64>,
    pub add: Option<Event>,
    pub request_key: &'a str,
    pub reason: &'a str,
    pub actor_name: &'a str,
    pub max_shift_hours: i64,
}

/// Marks the wrong punch, records its replacement on the same day and
/// projects the day again. Returns the change's id.
pub(crate) async fn correct(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    correction: Correction<'_>,
) -> Result<i64> {
    let tenant = scope.tenant();
    let actor = scope.user();
    let Correction {
        company_id,
        employee_id,
        date,
        remove,
        add,
        request_key,
        reason,
        actor_name,
        max_shift_hours,
    } = correction;
    let day = locked_day(tx.sql(), tenant, company_id, employee_id, date).await?;
    let (request_key, reason, actor_name) = (
        request_key.to_owned(),
        reason.to_owned(),
        actor_name.to_owned(),
    );
    tx.mutate(move |sql| {
        Box::pin(async move {
            let mut changes = Vec::with_capacity(5);
            let day = match day {
                Some(day) => day,
                None => {
                    let row = sql
                        .query_one(
                            &format!("INSERT INTO people_attendance_daily_summaries (tenant_id, company_id, employee_id, on_date, status) VALUES ($1, $2, $3, $4::text::date, 'in_progress') RETURNING {DAY_COLUMNS}"),
                            &[&tenant, &company_id, &employee_id, &date.to_string()],
                        )
                        .await?;
                    let day = read_day(&row)?;
                    changes.push(Change {
                        kind: "people_attendance_daily_summary".into(),
                        id: day.id,
                        old: json!({}),
                        new: day.audit_values(),
                    });
                    day
                }
            };
            let change: i64 = sql
                .query_one(
                    "INSERT INTO people_attendance_punch_changes (tenant_id, company_id, day_id, request_key, reason, actor_user_id, actor_name) VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING id",
                    &[&tenant, &company_id, &day.id, &request_key, &reason, &actor, &actor_name],
                )
                .await?
                .get(0);
            changes.push(Change {
                kind: "people_attendance_punch_change".into(),
                id: change,
                old: json!({}),
                new: json!({"company_id": company_id, "employee_id": employee_id, "day_id": day.id, "reason": reason, "actor_user_id": actor}),
            });
            if let Some(id) = remove {
                let row = sql
                    .query_one(
                        &format!("UPDATE people_attendance_clock_facts SET removed_by_change_id = $2 WHERE id = $1 RETURNING {EVENT_COLUMNS}"),
                        &[&id, &change],
                    )
                    .await?;
                let old = read_event(&row)?.audit_values();
                let mut new = old.clone();
                new["removed_by_change_id"] = json!(change);
                changes.push(Change {
                    kind: "people_attendance_clock_fact".into(),
                    id,
                    old,
                    new,
                });
            }
            if let Some(event) = add {
                let row = sql
                    .query_one(
                        &format!("INSERT INTO people_attendance_clock_facts (tenant_id, company_id, employee_id, day_id, event_key, event_type, source, occurred_at, timezone, actor_user_id, added_by_change_id) \
                                  VALUES ($1, $2, $3, $4, $5, $6, $7, $8::text::timestamptz, $9, $10, $11) RETURNING {EVENT_COLUMNS}"),
                        &[
                            &tenant,
                            &company_id,
                            &employee_id,
                            &day.id,
                            &event.key,
                            &event.event_type.as_str(),
                            &event.source,
                            &event.occurred_at.to_string(),
                            &event.timezone,
                            &actor,
                            &change,
                        ],
                    )
                    .await?;
                let saved = read_event(&row)?;
                changes.push(Change {
                    kind: "people_attendance_clock_fact".into(),
                    id: saved.id,
                    old: json!({}),
                    new: saved.audit_values(),
                });
            }
            changes.push(reproject(sql, &day, max_shift_hours).await?);
            Ok((change, changes))
        })
    })
    .await
    .map_err(AttendanceError::from)
}
