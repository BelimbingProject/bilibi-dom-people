//! The contact facts the employee page shows, each through its Core owner.
use bilibi_affiliation::AffiliationService;
use bilibi_database::{Db, Error, Result};
use bilibi_party_ids::{AffiliationId, PersonId};
use bilibi_people_workforce::{DirectoryEmployee, Employment};
use bilibi_person::PersonService;
use bilibi_tenancy::Scope;

/// One fact: its page key and label, and its value when this person may see
/// it. A withheld value is not a blank one.
pub(crate) struct Contact {
    pub(crate) key: &'static str,
    pub(crate) label: &'static str,
    pub(crate) shown: bool,
    pub(crate) value: Option<String>,
}

/// Person and Affiliation owners apply their own read capabilities and
/// contact masks. Missing permission is a restricted fact, not a blank.
pub(crate) async fn read(
    persons: &PersonService,
    affiliations: &AffiliationService,
    db: &Db,
    scope: &Scope,
    employee: &DirectoryEmployee,
    employment: Option<&Employment>,
) -> Result<Vec<Contact>> {
    let mut contacts = Vec::new();
    let person = match employment {
        Some(employment) => {
            let id = PersonId::new(employment.person_id).map_err(|_| Error::Internal)?;
            visible(persons.read(db, scope, id).await)?
        }
        None => None,
    };
    for (key, label) in [("email", "Personal email"), ("phone", "Personal phone")] {
        let person = person
            .as_ref()
            .filter(|person| !person.restricted.iter().any(|field| field == key));
        contacts.push(Contact {
            key,
            label,
            shown: person.is_some(),
            value: person.and_then(|person| match key {
                "email" => person.email.clone(),
                _ => person.phone.clone(),
            }),
        });
    }
    let affiliation = match employment {
        Some(employment) => {
            let id = AffiliationId::new(employment.affiliation_id).map_err(|_| Error::Internal)?;
            visible(affiliations.read(db, scope, id).await)?
        }
        None => None,
    };
    for (key, label) in [
        ("title", "Designation"),
        ("work_email", "Email"),
        ("work_phone", "Work phone"),
    ] {
        let (shown, value) = match &affiliation {
            Some(read) if !read.restricted.iter().any(|field| field == key) => (
                true,
                match key {
                    "title" => read.affiliation.title.clone(),
                    "work_email" => read.affiliation.work_email.clone(),
                    _ => read.affiliation.work_phone.clone(),
                },
            ),
            // The directory already shows the work email.
            None if key == "work_email" && employee.employee.email.is_some() => {
                (true, employee.employee.email.clone())
            }
            _ => (false, None),
        };
        contacts.push(Contact {
            key,
            label,
            shown,
            value,
        });
    }
    Ok(contacts)
}

fn visible<T>(read: Result<T>) -> Result<Option<T>> {
    match read {
        Ok(found) => Ok(Some(found)),
        Err(Error::Forbidden | Error::Unauthorized | Error::NotFound) => Ok(None),
        Err(error) => Err(error),
    }
}
