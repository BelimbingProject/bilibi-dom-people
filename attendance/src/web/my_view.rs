//! Rendering helpers for [`super::my::MyAttendance`], split out to keep each module small.
use super::my::{render, MyAttendance};
use crate::DayStatus;
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_people_workforce::authorization;
use bilibi_ui::{
    Badge, BadgeKind, Button, ButtonVariant, Choice, ConfirmDialog, EmptyState, Field, FlashMap,
    FlexRow, FlexTable, Html, InputKind, LocationAction, StatusKind, TableEmpty, NO_FLASH,
};

#[derive(Template)]
#[template(path = "my.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    subtitle: String,
    available: bool,
    self_clock_enabled: bool,
    clock: Html,
    clock_hint: String,
    days: Html,
    shifts: Html,
    requests: Html,
    fields: Vec<Field>,
    submit: Html,
    adjustment_title: &'static str,
    adjustment_hint: String,
    requests_title: &'static str,
    confirmation: Html,
    unavailable: Html,
}

impl MyAttendance {
    fn table(
        &self,
        index: usize,
        id: &str,
        caption: &str,
        event: &str,
        rows: Vec<FlexRow>,
        actions: bool,
        empty: EmptyState,
    ) -> Result<Html> {
        let c = &self.columns[index];
        let none = rows.is_empty();
        let mut table = FlexTable::new(id, c.flex_columns(), rows)
            .sorted(self.lists[index].sort_by.as_deref(), None);
        table.event = event;
        table.zoom = c.zoom;
        table.suggestions = c.flex_suggestions();
        table.caption = caption;
        table.actions = actions;
        if none {
            table.empty = Some(TableEmpty::State(empty));
        }
        render(&table)
    }

    pub(super) fn render(&self) -> Result<String> {
        let mut flash = NO_FLASH;
        if let Some((kind, text)) = &self.flash {
            match kind {
                StatusKind::Success => flash.success = text,
                _ => flash.error = text,
            }
        }
        let mut view = View {
            flash,
            subtitle: String::new(),
            available: self.records.is_some(),
            self_clock_enabled: false,
            clock: Html::EMPTY,
            clock_hint: String::new(),
            days: Html::EMPTY,
            shifts: Html::EMPTY,
            requests: Html::EMPTY,
            fields: vec![],
            submit: Html::EMPTY,
            adjustment_title: "Record a missed punch",
            adjustment_hint: String::new(),
            requests_title: "Missed punches",
            confirmation: Html::EMPTY,
            unavailable: render(
                &EmptyState::missing(
                    "Attendance is unavailable for this account.",
                    "Ask your administrator to link your account to your employee record.",
                )
                .id("my-attendance-unavailable"),
            )?,
        };
        if let Some(r) = &self.records {
            view.self_clock_enabled = r.rules.self_clock_enabled;
            if r.requires_approval && !r.approvers.is_empty() {
                view.subtitle = authorization::approver_sentence(&r.approvers, "missed punches");
            }
            if r.rules.self_clock_enabled {
                if r.rules.location_required {
                    view.clock_hint = "Allow browser location inside an approved clocking location, or record a missed punch below.".into();
                }
                for (event, label) in [("in", "Clock in"), ("out", "Clock out")] {
                    let id = format!("my-attendance-clock-{event}");
                    let action = if r.rules.location_required {
                        let mut button = LocationAction::new(&id, "clock", label)
                            .value("event_type", event)
                            .sending("Recording clock event…");
                        if !r.can_clock {
                            button = button.disabled();
                        }
                        render(&button)?
                    } else {
                        render(&Button {
                            id: &id,
                            event: "clock",
                            name: "event_type",
                            value: event,
                            disabled: !r.can_clock,
                            working: "Recording clock event…",
                            body: Html::text(label),
                            ..Default::default()
                        })?
                    };
                    view.clock.push(&action);
                }
                if !r.can_clock {
                    view.clock.push(&render(&EmptyState::missing(
                        "Self clocking is unavailable for this account.",
                        "",
                    ))?);
                }
            } else {
                let mut empty = EmptyState::missing(
                    "Self clocking is off.",
                    if r.can_manage_rules {
                        "Turn it on in Attendance rules to clock in from the browser."
                    } else {
                        "Ask your administrator to turn it on in Attendance rules."
                    },
                )
                .id("my-attendance-clocking-off");
                if r.can_manage_rules {
                    empty.action = render(&Button {
                        id: "my-attendance-open-rules",
                        href: "/people/attendance/rules",
                        body: Html::text("Attendance rules"),
                        ..Button::default()
                    })?;
                }
                view.clock = render(&empty)?;
            }
            let days = r
                .days
                .iter()
                .map(|d| {
                    let (kind, label) = match d.status {
                        DayStatus::ReadyForReview => (BadgeKind::Success, "Ready for review"),
                        DayStatus::InProgress => (BadgeKind::Neutral, "In progress"),
                        DayStatus::ExceptionPending => (
                            BadgeKind::Warning,
                            match d.missing_break {
                                Some(crate::EventType::BreakIn) => "Missing break in",
                                Some(crate::EventType::BreakOut) => "Missing break out",
                                _ => "Exception pending",
                            },
                        ),
                    };
                    Ok(FlexRow::new(d.on_date.to_string())
                        .slot(
                            "date",
                            Html::text(
                                &bilibi_datetime::DisplayContext::anonymous()
                                    .render_date(d.on_date),
                            ),
                        )
                        .slot("status", render(&Badge::status(kind, label))?)
                        .slot(
                            "minutes",
                            if d.status == DayStatus::ReadyForReview {
                                Html::text(&d.worked_minutes.to_string())
                            } else {
                                Html::text("—")
                            },
                        ))
                })
                .collect::<Result<Vec<_>>>()?;
            view.days = self.table(
                0,
                "my-attendance-days",
                "Recent days",
                "days_grid",
                days,
                false,
                EmptyState::missing(
                    "No clock events yet.",
                    "Your recorded days will appear here.",
                )
                .id("my-attendance-empty"),
            )?;
            let shifts = r
                .shifts
                .iter()
                .map(|s| {
                    let hours = |minute: Option<i32>| {
                        minute
                            .map(|m| format!("{:02}:{:02}", m / 60, m % 60))
                            .unwrap_or_default()
                    };
                    let label = if s.kind == "rest" {
                        "Rest day".into()
                    } else {
                        let pause = s
                            .break_minutes
                            .filter(|&n| n > 0)
                            .map(|n| format!(" · {n} min break"))
                            .unwrap_or_default();
                        format!(
                            "{} ({}) {}–{}{pause}",
                            s.shift_name.as_deref().unwrap_or(""),
                            s.shift_code.as_deref().unwrap_or(""),
                            hours(s.start_minute),
                            hours(s.end_minute)
                        )
                    };
                    FlexRow::new(&s.on_date)
                        .slot(
                            "date",
                            Html::text(
                                &s.on_date
                                    .parse::<jiff::civil::Date>()
                                    .map(|date| {
                                        bilibi_datetime::DisplayContext::anonymous()
                                            .render_date(date)
                                    })
                                    .unwrap_or_else(|_| s.on_date.clone()),
                            ),
                        )
                        .slot("shift", Html::text(&label))
                })
                .collect();
            view.shifts = self.table(
                1,
                "my-attendance-shifts",
                "Upcoming shifts",
                "shifts_grid",
                shifts,
                false,
                EmptyState::missing("No published shifts for the next 14 days.", "")
                    .id("my-attendance-shifts-empty"),
            )?;
            let mut has_actions = false;
            let mut requests = Vec::with_capacity(r.requests.len());
            for a in &r.requests {
                let time = crate::adjustment_reads::proposed_time_text(&a.proposed_at, &a.timezone);
                let can_cancel = a.status == "pending"
                    && (!a.approval_pending || a.requested_by_user_id == r.user_id);
                let action = if can_cancel {
                    has_actions = true;
                    let id = a.id.to_string();
                    render(&Button {
                        event: "cancel_adjustment",
                        name: "id",
                        value: &id,
                        body: Html::text("Cancel"),
                        ..Default::default()
                    })?
                } else {
                    Html::EMPTY
                };
                let (badge_kind, badge_label) = match a.status.as_str() {
                    "recorded" => (BadgeKind::Success, "Recorded"),
                    "approved" => (BadgeKind::Success, "Approved"),
                    "rejected" => (BadgeKind::Danger, "Rejected"),
                    "pending" => (BadgeKind::Warning, "Pending"),
                    "cancelled" => (BadgeKind::Neutral, "Cancelled"),
                    other => (BadgeKind::Neutral, other),
                };
                let mut item = FlexRow::new(format!("my-adjustment-{}", a.id))
                    .slot(
                        "event",
                        Html::text(crate::breaks::punch_label(&a.event_type)),
                    )
                    .slot("time", Html::text(&time))
                    .slot("status", render(&Badge::status(badge_kind, badge_label))?)
                    .slot(
                        "by",
                        Html::text(a.decided_by_name.as_deref().unwrap_or("—")),
                    )
                    .slot(
                        "note",
                        Html::text(a.decision_note.as_deref().unwrap_or(a.reason.as_str())),
                    );
                item.actions = action;
                requests.push(item);
            }
            view.requests_title = if r.requires_approval {
                "Adjustment requests"
            } else {
                "Missed punches"
            };
            view.requests = self.table(
                2,
                "my-attendance-requests",
                view.requests_title,
                "requests_grid",
                requests,
                has_actions,
                EmptyState::missing(
                    if r.requires_approval {
                        "You have no adjustment requests."
                    } else {
                        "No missed punches recorded yet."
                    },
                    "",
                )
                .id("my-attendance-requests-empty"),
            )?;
            let value = |key: &str| self.form.get(key).cloned().unwrap_or_default();
            view.fields = vec![
                Field::in_form("adjustment", "event_type")
                    .wrapper_class("mb-0")
                    .label("Clock event")
                    .kind(InputKind::Select)
                    .required()
                    .options(vec![
                        Choice::new("Clock in", "in"),
                        Choice::new("Clock out", "out"),
                        Choice::new("Break in", "break_in"),
                        Choice::new("Break out", "break_out"),
                    ])
                    .value(
                        self.form
                            .get("event_type")
                            .map(String::as_str)
                            .unwrap_or("in"),
                    ),
                Field::in_form("adjustment", "local_at")
                    .wrapper_class("mb-0")
                    .label("Time")
                    .kind(InputKind::DatetimeLocal)
                    .required()
                    .value(value("local_at")),
                Field::in_form("adjustment", "reason")
                    .wrapper_class("mb-0 sm:col-span-2")
                    .label("Reason")
                    .required()
                    .attr("maxlength", "500")
                    .value(value("reason")),
            ];
            if let Ok(zone) = jiff::tz::TimeZone::get(&r.rules.timezone) {
                match crate::adjustments::punch_time(&value("local_at"), &zone) {
                    Ok(crate::adjustments::PunchTime::Repeated(times)) => {
                        let mut choices = vec![Choice::new("Choose a time", "")];
                        for (label, at) in ["First", "Second"].into_iter().zip(times) {
                            let offset = zone.to_offset(at).to_string();
                            let utc = bilibi_datetime::utc_offset_label(&r.rules.timezone, at)
                                .unwrap_or_default();
                            choices.push(Choice::new(format!("{label} ({utc})"), offset));
                        }
                        view.fields.insert(
                            2,
                            Field::in_form("adjustment", "offset")
                                .wrapper_class("mb-0 sm:col-span-2")
                                .label("Which occurrence?")
                                .kind(InputKind::Select)
                                .options(choices)
                                .value(value("offset"))
                                .required(),
                        );
                    }
                    Err(crate::AttendanceError::SkippedTime) => {
                        view.fields[1]
                            .errors
                            .push(crate::AttendanceError::SkippedTime.to_string());
                    }
                    _ => (),
                }
            }
            view.adjustment_title = if r.requires_approval {
                "Request an adjustment"
            } else {
                "Record a missed punch"
            };
            view.submit = render(&Button {
                button_type: "submit",
                variant: ButtonVariant::Primary,
                body: Html::text(if r.requires_approval {
                    "Submit request"
                } else {
                    "Record punch"
                }),
                ..Default::default()
            })?;
            view.adjustment_hint = format!(
                "Missed punch within the last {} {} ({} time).",
                r.rules.adjustment_window_days,
                if r.rules.adjustment_window_days == 1 {
                    "day"
                } else {
                    "days"
                },
                r.rules.timezone
            );
        }
        if self.pending_cancel.is_some() {
            view.confirmation = render(&ConfirmDialog {
                id: "my-attendance-cancel-confirm",
                consequence: "Cancel this adjustment request?",
                detail: "This cannot be undone.",
                confirm: "Cancel request",
                working: "Cancelling…",
                confirm_event: "confirm_cancel",
                cancel_event: "cancel_confirmation",
            })?;
        }
        view.render().map_err(|_| Error::Internal)
    }
}
