//! The dialog that adds, changes or removes a punch.
use super::*;

/// The header button that opens the add dialog.
pub(super) fn opener() -> Result<Html> {
    let dialog = frame("", "", false, Html::EMPTY);
    render(&dialog.opener())
}

fn frame<'a>(title: &'a str, whose: &'a str, open: bool, body: Html) -> CreateDialog<'a> {
    CreateDialog {
        id: "punch-dialog",
        noun: "Punch",
        title,
        description: whose,
        open,
        open_event: "open_add",
        cancel_event: "close_punch",
        button_id: "punch-add",
        width: ModalWidth::Narrow,
        body,
    }
}

impl Punches {
    /// A time later than the day's clock in belongs to that day; an earlier
    /// one is the end of a night shift, so it is the next morning.
    fn local_at(&self, kind: EventType, time: &str, replaced: Option<i64>) -> Option<String> {
        let date = self.date?;
        let replaced = replaced.and_then(|id| self.punch(id));
        let kept = replaced
            .filter(|punch| self.clock_time(&punch.occurred_at) == time)
            .and_then(|punch| self.local(&punch.occurred_at))
            .map(|(on, _)| on);
        let on = if kind == EventType::In {
            date
        } else if let Some(on) = kept {
            on
        } else {
            let first_in = self.day.as_ref().and_then(|day| {
                day.punches.iter().find(|p| {
                    p.removed.is_none()
                        && p.event_type == EventType::In
                        && Some(p.id) != replaced.map(|r| r.id)
                })
            });
            let night = match first_in.and_then(|p| self.local(&p.occurred_at)) {
                Some((_, started)) => time.parse::<Time>().is_ok_and(|entered| entered <= started),
                None => replaced
                    .and_then(|p| self.local(&p.occurred_at))
                    .is_some_and(|(on, _)| on != date),
            };
            if night {
                date.tomorrow().ok()?
            } else {
                date
            }
        };
        Some(format!("{on}T{time}"))
    }

    pub(super) fn open(&mut self, action: Action) {
        self.close();
        self.request_key = uuid::Uuid::new_v4().to_string();
        match action {
            Action::Add => {
                let kind = self.day.as_ref().map_or(EventType::In, |day| {
                    if day.punches.iter().all(|p| p.removed.is_some())
                        || day.problems.contains(&PunchProblem::NoClockIn)
                    {
                        EventType::In
                    } else {
                        EventType::Out
                    }
                });
                self.form.insert("event_type".into(), kind.as_str().into());
            }
            Action::Change(id) => {
                if let Some(punch) = self.punch(id) {
                    let (kind, time) = (
                        punch.event_type.as_str().to_owned(),
                        self.clock_time(&punch.occurred_at),
                    );
                    self.form.insert("event_type".into(), kind);
                    self.form.insert("time".into(), time);
                }
            }
            Action::Remove(_) => {}
        }
        self.dialog = Some(action);
    }

    pub(super) async fn save(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        payload: &Value,
    ) -> Result<()> {
        let Some(action) = self.dialog else {
            return Ok(());
        };
        let form = params::form_values_checked(payload, FIELDS, params::FIELD_LIMIT)
            .map_err(Error::refused)?;
        let time_changed = form.get("time") != self.form.get("time");
        self.form = form;
        if time_changed {
            self.form.remove("offset");
        }
        self.errors.clear();
        self.refused = None;
        self.load(db, scope).await?;
        // The load closes the dialog when the day can no longer be read.
        if self.dialog.is_none() {
            return Ok(());
        }
        let (Some(company), Some(employee), Some(date)) =
            (self.company_id, self.employee_id, self.date)
        else {
            return Ok(());
        };
        let value = |key: &str| self.form.get(key).map_or("", String::as_str).to_owned();
        let mut input = json!({
            "company_id": company,
            "employee_id": employee,
            "date": date.to_string(),
            "reason": value("reason"),
            "request_key": self.request_key,
        });
        let replaced = match action {
            Action::Change(id) | Action::Remove(id) => Some(id),
            Action::Add => None,
        };
        if let Some(id) = replaced {
            input["remove_punch_id"] = json!(id);
        }
        if !matches!(action, Action::Remove(_)) {
            let Some(kind) = EventType::parse(&value("event_type")) else {
                self.errors
                    .push(FieldError::new("event_type", "Choose a punch."));
                return Ok(());
            };
            let time = value("time");
            let Some(local_at) = self
                .local_at(kind, &time, replaced)
                .filter(|_| time.parse::<Time>().is_ok())
            else {
                self.errors
                    .push(FieldError::new("time", "Enter a time, such as 18:00."));
                return Ok(());
            };
            input["event_type"] = json!(kind.as_str());
            input["local_at"] = json!(format!("{local_at}{}", value("offset")));
        }
        match self
            .core
            .submit(
                db,
                scope,
                credential,
                "save_punch",
                "people.attendance.punch.correct",
                input,
            )
            .await
        {
            Ok(_) => {
                self.close();
                self.flash.success(match action {
                    Action::Add => "Punch added.",
                    Action::Change(_) => "Punch changed.",
                    Action::Remove(_) => "Punch removed.",
                });
            }
            Err(error) => match crate::web::refusal(error)? {
                AttendanceError::Invalid(errors) => {
                    for error in errors {
                        if matches!(error.field, "reason" | "event_type") {
                            self.errors.push(error);
                        } else {
                            self.refused = Some(error.message);
                        }
                    }
                }
                error @ (AttendanceError::InvalidTime
                | AttendanceError::SkippedTime
                | AttendanceError::RepeatedTime
                | AttendanceError::FutureTime
                | AttendanceError::PunchOutsideDay
                | AttendanceError::PunchRecorded) => {
                    self.errors.push(FieldError::new("time", error.to_string()))
                }
                AttendanceError::PunchChanged => {
                    self.close();
                    self.flash.error(&AttendanceError::PunchChanged.to_string());
                }
                AttendanceError::Unauthorized => {
                    self.close();
                    self.flash
                        .error(&bilibi_ui::forbidden("correct punches for this company"));
                }
                other => self.refused = Some(other.to_string()),
            },
        }
        Ok(())
    }

    fn errors_of(&self, key: &str) -> Vec<String> {
        self.errors
            .iter()
            .filter(|error| error.field == key)
            .map(|error| error.message.clone())
            .collect()
    }

    fn field(&self, key: &str, label: &str, kind: InputKind) -> Field {
        Field::in_form(FIELDS, key)
            .id(format!("punch-{key}"))
            .label(label)
            .kind(kind)
            .value(self.form.get(key).cloned().unwrap_or_default())
            .errors(self.errors_of(key))
    }

    /// The two occurrences of a wall time the clocks went through twice.
    fn occurrence(&self) -> Option<Field> {
        let kind = EventType::parse(self.form.get("event_type")?)?;
        let replaced = match self.dialog? {
            Action::Change(id) => Some(id),
            _ => None,
        };
        let local = self.local_at(kind, self.form.get("time")?, replaced)?;
        let zone = self.zone()?;
        let PunchTime::Repeated(times) = punch_time(&local, &zone).ok()? else {
            return None;
        };
        let timezone = &self.day.as_ref()?.timezone;
        let mut choices = vec![Choice::new("Choose a time", "")];
        for (label, at) in ["First", "Second"].into_iter().zip(times) {
            let utc = bilibi_datetime::utc_offset_label(timezone, at).unwrap_or_default();
            choices.push(Choice::new(
                format!("{label} ({utc})"),
                zone.to_offset(at).to_string(),
            ));
        }
        Some(
            self.field("offset", "Which occurrence?", InputKind::Select)
                .options(choices)
                .required(),
        )
    }

    pub(super) fn dialog(&self) -> Result<Html> {
        let Some(action) = self.dialog else {
            return Ok(Html::EMPTY);
        };
        let mut body = Html::EMPTY;
        if let Some(message) = &self.refused {
            body.push(&alert(
                "punch-refused",
                StatusKind::Error,
                Html::text(message),
            )?);
        }
        let title = match action {
            Action::Add => "Add punch".to_owned(),
            Action::Change(_) => "Change punch".to_owned(),
            Action::Remove(id) => match self.punch(id) {
                Some(punch) => format!(
                    "Remove the {} {}?",
                    self.clock_time(&punch.occurred_at),
                    crate::breaks::punch_label(punch.event_type.as_str()).to_lowercase()
                ),
                None => "Remove this punch?".to_owned(),
            },
        };
        if !matches!(action, Action::Remove(_)) {
            body.push(&render(
                &self
                    .field("event_type", "Punch", InputKind::Select)
                    .options(
                        ["in", "out", "break_in", "break_out"]
                            .iter()
                            .map(|kind| Choice::new(crate::breaks::punch_label(kind), *kind))
                            .collect(),
                    )
                    .required(),
            )?);
            body.push(&render(
                &self.field("time", "Time", InputKind::Time).required(),
            )?);
            if let Some(field) = self.occurrence() {
                body.push(&render(&field)?);
            }
        }
        body.push(&render(
            &self
                .field("reason", "Reason", InputKind::Textarea)
                .attr("maxlength", "500")
                .required(),
        )?);
        let mut actions = render(&Button {
            button_type: "button",
            event: "close_punch",
            body: Html::text("Cancel"),
            ..Button::default()
        })?;
        actions.push(&match action {
            Action::Add => submit("Add punch")?,
            Action::Change(_) => submit("Save")?,
            Action::Remove(_) => render(&Button {
                button_type: "submit",
                variant: ButtonVariant::Danger,
                body: Html::text("Remove punch"),
                ..Button::default()
            })?,
        });
        let body = render(&Form {
            id: "punch-form",
            event: "save_punch",
            body,
            actions,
            ..Form::default()
        })?;
        // The dialog covers the chooser, so it says whose day this is.
        let whose = match (&self.day, self.date) {
            (Some(day), Some(date)) => format!(
                "{}, {}",
                day.employee_name,
                bilibi_datetime::DisplayContext::anonymous().render_date(date)
            ),
            _ => String::new(),
        };
        render(&frame(&title, &whose, true, body))
    }
}
