//! The dialogs of the Time clocks tab: add or edit a clock, what to enter in
//! the device, and the question before its secret is replaced.
use super::{html, Dialog, State};
use askama::Template;
use bilibi_database::Result;
use bilibi_ui::{
    Button, ButtonVariant, Choice, Combobox, ConfirmDialog, CreateDialog, Field, Form, Html,
    InputKind, Modal, ModalWidth,
};

fn button(event: &str, label: &str, id: i64, variant: ButtonVariant) -> Result<Html> {
    html(&Button {
        id: &event.replace('_', "-"),
        button_type: "button",
        event,
        name: "id",
        value: &id.to_string(),
        variant,
        body: Html::text(label),
        ..Button::default()
    })
}

impl State {
    pub(super) fn create_dialog(&self) -> CreateDialog<'static> {
        CreateDialog {
            id: "time-clock-form-dialog",
            noun: "Time clock",
            title: "Add time clock",
            description: "",
            open: false,
            open_event: "open_create",
            cancel_event: "close_dialog",
            button_id: "add-time-clock",
            width: ModalWidth::Narrow,
            body: Html::EMPTY,
        }
    }

    fn form(&self, editing: Option<i64>) -> Result<Html> {
        let mut body = html(
            &Field::in_form("clock", "name")
                .id("time-clock-name".to_owned())
                .label("Name")
                .kind(InputKind::Text)
                .value(self.value("name"))
                .attr("maxlength", "120")
                .required()
                .errors(self.errors_of("name")),
        )?;
        let chosen = self.value("clocking_location_id");
        let mut options: Vec<_> = self
            .locations
            .iter()
            .filter(|location| location.status == "active" || location.id.to_string() == chosen)
            .map(|location| Choice::new(&location.name, location.id.to_string()))
            .collect();
        // Nothing to choose is no question.
        if !options.is_empty() {
            options.insert(0, Choice::new("None", ""));
            body.push(&html(
                &Combobox::new("time-clock-location", "clock[clocking_location_id]")
                    .label("Clocking location")
                    .value(chosen)
                    .options(options)
                    .errors(self.errors_of("clocking_location_id")),
            )?);
        }
        let mut actions = html(&Button {
            button_type: "button",
            event: "close_dialog",
            body: Html::text("Cancel"),
            ..Button::default()
        })?;
        actions.push(&html(&Button {
            id: "time-clock-save",
            button_type: "submit",
            variant: ButtonVariant::Primary,
            working: "Saving…",
            body: Html::text(if editing.is_some() {
                "Save"
            } else {
                "Add time clock"
            }),
            ..Button::default()
        })?);
        html(&CreateDialog {
            open: true,
            title: if editing.is_some() {
                "Edit time clock"
            } else {
                "Add time clock"
            },
            body: html(&Form {
                id: "time-clock-form",
                event: "save_clock",
                body,
                actions,
                ..Form::default()
            })?,
            ..self.create_dialog()
        })
    }

    pub(super) fn dialog(&self) -> Result<Html> {
        match &self.dialog {
            Dialog::None => Ok(Html::EMPTY),
            Dialog::Form(editing) => self.form(*editing),
            Dialog::Connection(id, secret) => {
                let Some(clock) = self.clock(*id) else {
                    return Ok(Html::EMPTY);
                };
                let mut actions = Html::EMPTY;
                if secret.is_none() {
                    actions.push(&button(
                        "replace_secret",
                        "Replace secret",
                        *id,
                        ButtonVariant::Secondary,
                    )?);
                }
                actions.push(&button(
                    "close_dialog",
                    "Close",
                    *id,
                    ButtonVariant::Primary,
                )?);
                let body = html(&Connection {
                    address: self.address.as_deref(),
                    site_off: self.site_off("time-clock-dialog-site-off")?,
                    clock_id: &id.to_string(),
                    secret: secret.as_deref(),
                    actions,
                })?;
                html(&Modal {
                    id: "time-clock-connection",
                    title: &format!("Connect {}", clock.name),
                    cancel_event: "close_dialog",
                    description: if secret.is_some() {
                        "The secret is shown only once."
                    } else {
                        ""
                    },
                    body,
                    ..Modal::default()
                })
            }
            Dialog::Replace(id) => {
                let Some(clock) = self.clock(*id) else {
                    return Ok(Html::EMPTY);
                };
                html(&ConfirmDialog {
                    id: "time-clock-replace",
                    consequence: &format!("Replace the secret of {}?", clock.name),
                    detail: "The clock cannot send punches until you enter the new secret in it.",
                    confirm: "Replace",
                    working: "Replacing…",
                    confirm_event: "confirm_replace",
                    cancel_event: "close_dialog",
                })
            }
        }
    }
}

#[derive(Template)]
#[template(path = "time_clock_connection.html")]
struct Connection<'a> {
    address: Option<&'a str>,
    site_off: Html,
    clock_id: &'a str,
    secret: Option<&'a str>,
    actions: Html,
}
