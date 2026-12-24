Use these operations to create or update a company's employment records.

## Check employment types first

Every employment needs an active `employment_type` code for the company. Call `people.reference_data.entry.list` with `company_id` and `kind: "employment_type"` to see the active choices. A new company already accepts the three starter codes (`full_time`, `part_time`, `contract`) without creating rows first.

To use a custom employment type (for example `"permanent"`), add `people.reference_data.entry.create` (`company_id`, `kind: "employment_type"`, `code`, `label`) as an earlier step in the same plan before `people.workforce.employment.create`.

## Chain a new contact and employment in one plan

You can create a contact and employ them in one reviewed plan using `{"$ref": "N.id"}`:

1. **Namecard contact + employment (2 steps):**
   - Step 1: `core.affiliation.contact.create` (`name`, `organisation_id`, and optional `title`, `work_email`, `work_phone`, dates). This creates both the Person and their affiliation at that company; its created ref (`1.id`) is the `person_id`.
   - Step 2: `people.workforce.employment.create` with `company_id`, `person_id: {"$ref": "1.id"}`, `employment_type`, `status`, and optional `employee_number`, dates, and `supervisor_employment_id`. Omit `affiliation_id`: Workforce resolves the person's sole available linked affiliation at that company automatically.
2. **Person + affiliation + employment (3 steps):**
   - Step 1: `core.person.create` (`name`, `kind: "human"`, optional personal contacts or `company`).
   - Step 2: `core.affiliation.create` (`person_id: {"$ref": "1.id"}`, `organisation_id`).
   - Step 3: `people.workforce.employment.create` (`company_id`, `person_id: {"$ref": "1.id"}`, `affiliation_id: {"$ref": "2.id"}`, `employment_type`, `status`).
3. **Manager + direct report in one plan:**
   - `people.workforce.employment.create` declares the created `employment` record at `/id`, so a later `people.workforce.employment.create` step can set `supervisor_employment_id: {"$ref": "N.id"}`.

Omit `employee_number` to let Workforce generate the company's next free `E-NNNNNN` number. Valid `status` values are `pending`, `probation`, `active`, `inactive`, and `terminated`.

## Update an employment

Read the employee with `people.employee_workspace.employee.get`. It gives the current values, the `version`, and the employment types and departments to choose from. Then call `people.workforce.employment.update` with `company_id`, `employee_id`, the `version` you read, `field` (`employee_number`, `employment_type`, `status`, `employment_start`, `employment_end`, `supervisor_employment_id`, or `department_id`), and `value` (empty string clears nullable dates and IDs).

## Refusals

Creation requires `people.workforce.employment.manage`, `people.employees.view`, `admin.person.list`, `admin.affiliation.list`, and `admin.affiliation.prove` for the company. Unknown `employment_type` codes, invalid statuses or dates, duplicate employee numbers or affiliations, non-working supervisors, and archived companies are refused at plan preview as well as commit.
