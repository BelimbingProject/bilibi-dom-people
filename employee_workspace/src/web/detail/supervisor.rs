//! The supervisor fact: names the current supervisor and searches the
//! company's working employees only while its box is open.
use super::*;
use bilibi_ui::{InlinePicker, PickerHit};

/// The open box: the version it was opened at, so a choice never overwrites a
/// change made since, and what was typed and found.
pub(super) struct SupervisorBox {
    version: i64,
    query: String,
    hits: Vec<PickerHit>,
}

impl Detail {
    pub(super) async fn load_supervisor(
        &mut self,
        db: &Db,
        scope: &Scope,
        company: i64,
    ) -> Result<()> {
        let supervisor = self
            .employment
            .as_ref()
            .and_then(|employment| employment.supervisor_employment_id);
        self.supervisor = match supervisor {
            Some(id) => match self.core.workspace.employee(db, scope, company, id).await {
                Ok(row) => Some(row),
                Err(WorkspaceError::Workforce(WorkforceError::Failed(e))) => return Err(e),
                Err(_) => None,
            },
            None => None,
        };
        if !self.can_employ {
            self.supervisor_box = None;
        }
        Ok(())
    }
    /// Finds the open box's choices; only an open box reads other employees.
    async fn search_supervisors(&mut self, db: &Db, scope: &Scope) -> Result<()> {
        let (Some(open), Some(company)) = (&mut self.supervisor_box, self.company) else {
            return Ok(());
        };
        let client = db.get().await?;
        open.hits = match self
            .core
            .workforce
            .supervisor_choices(&**client, scope, company, self.id, &open.query)
            .await
        {
            Ok(choices) => choices
                .into_iter()
                .map(|choice| PickerHit {
                    value: format!("employee:{}", choice.id),
                    label: choice.name,
                    kind_label: choice.employee_number,
                    instant: None,
                })
                .collect(),
            Err(WorkforceError::Failed(error)) => return Err(error),
            Err(_) => vec![],
        };
        Ok(())
    }
    pub(super) fn supervisor_fact(&self, employment: &Employment, editable: bool) -> Result<Html> {
        let id = employment.supervisor_employment_id;
        let name = match (id, &self.supervisor) {
            (None, _) => String::new(),
            (Some(_), Some(row)) => format!(
                "{} · {}",
                row.employee.display_name, row.employee.employee_number
            ),
            (Some(id), None) => format!("Employee {id}"),
        };
        let open = self.supervisor_box.as_ref().filter(|_| editable);
        render(&InlinePicker {
            id: "employee-supervisor".into(),
            label: "Supervisor".into(),
            form_id: "employee-supervisor-form".into(),
            search_name: "supervisor[search]".into(),
            display: Html::text(if name.is_empty() { "None" } else { &name }),
            editable,
            editing: open.is_some(),
            query: open.map(|open| open.query.clone()).unwrap_or_default(),
            placeholder: if name.is_empty() {
                "Search by name or number".into()
            } else {
                name
            },
            selected: id.map(|id| format!("employee:{id}")).unwrap_or_default(),
            hits: open.map(|open| open.hits.clone()).unwrap_or_default(),
            open_event: "change_supervisor".into(),
            search_event: "supervisor_search".into(),
            pick_event: "pick_supervisor".into(),
            clear_event: if id.is_some() {
                "clear_supervisor".into()
            } else {
                String::new()
            },
            clear_label: "Remove supervisor".into(),
            cancel_event: "keep_supervisor".into(),
            key: String::new(),
            status: self.commits.get("supervisor_employment_id"),
        })
    }
    pub(super) async fn supervisor_event(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        kind: &str,
        payload: &Value,
    ) -> Result<()> {
        match kind {
            "change_supervisor" | "supervisor_search" | "pick_supervisor" | "clear_supervisor"
                if !self.can_employ =>
            {
                self.supervisor_box = None;
                self.error(&bilibi_ui::forbidden(WRITE_REFUSAL_ACTION));
            }
            "change_supervisor" => {
                if let Some(employment) = &self.employment {
                    self.commits = CommitStates::default();
                    self.supervisor_box = Some(SupervisorBox {
                        version: employment.version,
                        query: String::new(),
                        hits: vec![],
                    });
                    self.search_supervisors(db, scope).await?;
                }
            }
            "supervisor_search" => {
                let typed = params::form_values_checked(payload, "supervisor", params::FIELD_LIMIT)
                    .map_err(bilibi_database::Error::refused)?;
                if let Some(open) = &mut self.supervisor_box {
                    let query = typed.get("search").map_or("", String::as_str);
                    open.query = query.chars().take(100).collect();
                    self.search_supervisors(db, scope).await?;
                }
            }
            "keep_supervisor" => {
                self.supervisor_box = None;
                self.commits = CommitStates::default();
            }
            "pick_supervisor" | "clear_supervisor" => {
                if let Some(open) = self.supervisor_box.take() {
                    let (event, chosen) = if kind == "clear_supervisor" {
                        ("clear_supervisor", "")
                    } else {
                        let record = string(payload, "record");
                        let id = record.strip_prefix("employee:").unwrap_or("");
                        ("pick_supervisor", id)
                    };
                    let change = serde_json::json!({
                        "id": self.id.to_string(),
                        "field": "supervisor_employment_id",
                        "value": chosen,
                        "version": open.version.to_string(),
                    });
                    if event == "pick_supervisor" && chosen.is_empty() {
                        self.error("Choose a supervisor from the list.");
                    } else {
                        self.save_inline(db, scope, credential, event, &change)
                            .await;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}
