# Attendance

Module ID: `people/attendance`, crate `bilibi-people-attendance`. Time and attendance: a company's clock facts and the days projected from them, its shift templates, its clocking locations and its attendance rules. It also plans and publishes rosters, handles missing-punch requests, and stores allowance rule versions. Settings, roster planner, attendance approvals and self-service pages are available. This README is the owner contract; the Bilimbi source it ports is [`attendance/docs/README.md`](https://github.com/BelimbingProject/b-dom-people/blob/main/attendance/docs/README.md).

## Public API

Resolve `Attendance` from the registry as `people/attendance.attendance` (`bilibi_people_attendance::SERVICE`) and call it with the sealed `Scope` you were handed and an explicit platform company id. Companies and employees are read only through `people/workforce`; a stale or unavailable workforce read refuses the operation (`Unavailable`). Results are typed records; the schema is private.

| Function | Capability | Does |
| --- | --- | --- |
| `rules` | none | The company's five rules (`Rules`) |
| `put_rules` | `people.attendance.rules.manage` | Stores the given rules (`RuleChanges`; `None` keeps a value); a bad value is `InvalidRules`; returns the rules as they now read |
| `record_clock` | none, see below | Records one clock fact for a working employee and projects the day; returns the `ClockEvent` |
| `list_days` | none | The 31 most recent days of one working employee, newest first (`Day`) |
| `self_days` | `people.attendance.self.view` | The same for the signed-in account's own linked working employee, resolved now; an unlinked account is `NotLinked` |
| `punch_day` | `people.attendance.punches.manage` | One employee's punches on one local date, with what payroll cannot use (`PunchDay`) |
| `correct_punches` | `people.attendance.punches.manage` | [Adds, changes or removes one punch](#correcting-punches) with a reason |
| `pay_days_on` | `people.attendance.time.view` | [Clock and roster time for payroll](#time-for-payroll), read on the caller's connection |
| `list_shift_templates` | none | The company's shift templates, active first then by code |
| `create_shift_template` | `people.attendance.rules.manage` | Adds one (`NewShiftTemplate`); refusals are `Invalid` field errors |
| `set_shift_template_status` | `people.attendance.rules.manage` | `active` or `retired`, else `InvalidStatus`; another company's or missing is `NotFound` |
| `list_clocking_locations` | none | The company's clocking locations, active first then by code |
| `create_clocking_location` | `people.attendance.rules.manage` | Adds one (`NewClockingLocation`); refusals are `Invalid` field errors |
| `set_clocking_location_status` | `people.attendance.rules.manage` | `active` or `retired`, else `InvalidStatus` |
| `time_clocks` | `people.attendance.clocks.manage` | The company's time clocks by name (`TimeClock`), with the last punch and the last refusal, never a secret |
| `create_time_clock_in`, `replace_time_clock_secret_in` | `people.attendance.clocks.manage` | Adds a clock or makes a new secret on the caller's transaction; the secret is in the returned `IssuedTimeClock` only |
| `update_time_clock_in`, `switch_time_clock_in` | `people.attendance.clocks.manage` | Changes the name and clocking location, or switches the clock on or off |
| `clock_address` | none | Where clocks send punches; `None` while the public site of the tenant is off |

Every operator write authorizes its capability on every call through the Workforce `Authorization` helpers with the scope it was handed, so a grant revoked while a page stays connected refuses the next event (`Unauthorized`); a company the scope cannot see is `NotFound`. Inside its mutation transaction a write holds the company's writable lock first (an archived company is `CompanyArchived`), rechecks the operator's grant after waiting for that lock, and records every row it touches as a `Change`. A clock proves working employment through Workforce's `working_employee_ids_on` on its own transaction and resolves rules and active locations under the same lock, so a queued clock observes a preceding rule change or retirement.

`record_clock` has no capability of its own, as in Bilimbi: the caller authorizes what it records. Self-clocking proves the signed-in employee with `people.attendance.self.view` and the company's `self_clock_enabled` rule; a missed punch recorded with no approval rule is recorded by that employee; an approved adjustment is recorded by its approver; a time clock is authenticated by its signature (below). The scope's actor is recorded as the fact's actor; a fact from a time clock has no actor and names the clock (`time_clock_id`). An employee who is not a working employee of the company is `NotFound`.

## Clock facts and days

`record_clock` is idempotent by company, source and key: a replay with the same employee, type, instant and actor answers the recorded event, and one with different facts is `EventKeyConflict`. The key is 1 to 160 bytes and the source 1 to 32 (`InvalidEvent` otherwise); the type is `in`, `out`, `break_in` or `break_out`; the instant is kept to the second. A break pairs one `break_in` with one `break_out` inside a shift. Devices may use either label to start a break. Punch time determines the order, even when a clock sends the pair in reverse.

A fact's local date is its instant in the company's attendance time zone. A clock-in opens its own local date. Other punches go to that date if it has an open shift. Otherwise they go to the previous date if its latest in/out punch is a clock-in within the maximum shift length. They stay on their own date if neither condition applies. The projection checks each shift against the maximum separately.

| Day status | When |
| --- | --- |
| `in_progress` | Valid punch sequence with a shift still open. The day read shows `exception_pending` once the maximum shift length has elapsed since the running shift's clock-in. |
| `ready_for_review` | Each shift closes within the maximum length, all breaks are paired and the day has positive working time. `worked_minutes` excludes breaks and gaps between shifts. |
| `exception_pending` | Invalid sequence, such as an unpaired break on a closed shift, an unmatched clock-out, a second clock-in before a clock-out, or a shift beyond the maximum length. The punches remain recorded. |

A fact may carry coordinates (both or neither, within ±90 and ±180, kept to six decimals; `InvalidEvent` otherwise). The fact records the nearest active clocking location whose radius contains the point. When the company's `location_required` rule is on, a fact without coordinates is `LocationRequired` and one outside every active location is `OutsideClockingLocation`. Browser coordinates are browser-reported evidence, not proof against spoofing.

### Correcting punches

`correct_punches(scope, &PunchCorrection)` removes a punch, adds one, or does both to change it. It needs a reason of 1 to 500 characters and a request key, and writes one `people_attendance_punch_changes` row naming who and why. A removed punch stays stored and marked: days, pay, break requests and shift routing no longer count it, and a time clock that sends it again is answered with the stored punch without counting it. The added punch has source `correction`, its actor is the signed-in account and it needs no clocking location. The day is projected again in the same transaction (`people.attendance.punches_corrected`).

The new time is on the day's date, or on the next date for any type but clock in. The punch being removed must still count on that day (`PunchChanged`), the same punch cannot be added twice (`PunchRecorded`), and the employee must have worked for the company on the date (`NotEmployed`). When the company reviews missed punches, an account cannot correct its own employee's punches (`OwnPunches`). A repeat with the same key and facts changes nothing; with different facts it is `RequestKeyConflict`.

A day already added to a pay run keeps the pay it had. [Payroll refuses to add it again with different details](../payroll/README.md#pay-for-hours-or-days).

`/people/attendance/punches` (**People → Team → Punches**) opens one employee's day. It shows what is missing, the rostered hours, any missed punch waiting for approval and every punch including removed ones. A page that sends a person there adds `return_to`, a path on this site, and gets a link back.

### Time for payroll

`pay_days_on` returns the employment, local date, source record ID, optional whole minutes and shift spans as pairs of Unix timestamps in seconds. It returns only dates in the [eligible employment range](../workforce/README.md#reading-on-a-callers-connection) inside the requested period.

Clock time uses the recorded day status and the same punch calculation as the day summary. It sums closed shifts, subtracts paired breaks (either direction first), excludes gaps between shifts and truncates to whole minutes once per day. Incomplete or ambiguous punches leave the minutes unavailable. Published shift time uses the hours and break saved at publication and assigns overnight shifts to their start date. The attendance time zone saved with each shift resolves its span to instants. A start or end skipped by a clock change falls at the instant of the change. Repeated times use the earlier occurrence. Scheduled minutes still determine pay. If no time remains between the resolved endpoints, the day has no span or minutes and payroll requires a revised shift or punches for that date.

Clock time and hourly roster time check for overlaps, including rows on the adjacent dates outside the period. Spans describe the full shift from start to end, including breaks, so Payroll can [compare shifts against accepted earnings](../payroll/README.md#pay-for-hours-or-days).

## Shift templates and clocking locations

A shift template is a code (1 to 40 characters, `^[A-Za-z0-9][A-Za-z0-9_.-]*$`, unique in the company), a name (1 to 120), local start and end times stored as minutes past midnight in the company's attendance time zone (an end at or before the start crosses midnight; `ShiftTemplate::span_minutes` and `shifts::clock` give the span and `HH:MM`), and break minutes shorter than the shift. A clocking location is a code and name as above, a point and a radius of 1 to 100,000 meters. Refused values come back as `Invalid` field errors in Bilimbi's changeset words ("can't be blank", "has invalid format", "has already been taken", "must differ from the start", "must be shorter than the shift", "must be greater than or equal to -90", …), for the page to turn into its flash sentence. Both are retired, never deleted, so published rosters and recorded facts keep their meaning; a retired location places no new fact.

## Company rules

Five company-scoped Base Settings, each with the editor capability `people.attendance.rules.manage` (group "People"), edited together on `/people/attendance/rules` or individually through the Settings editor:

| Setting | Default | Meaning |
| --- | --- | --- |
| `people.attendance.timezone` | `Etc/UTC` | Local date and time for clock events, rosters and requests; a convertible IANA name (`bilibi_datetime::valid_timezone`) |
| `people.attendance.self_clock_enabled` | off | Linked employee accounts may clock themselves |
| `people.attendance.max_shift_hours` | 16 | Hours after clock-in that a shift stays open (1 to 24) |
| `people.attendance.location_required` | off | Clock events need coordinates inside an active clocking location, except for time clocks and recorded or approved missed punches |
| `people.attendance.adjustment_window_days` | 7 | Days, counting today, for which an employee may request an adjustment (1 to 366) |

`put_rules` validates the given values (`InvalidRules`: the sentence a page shows is "Enter a valid time zone, a shift length of 1 to 24 hours, and an adjustment window of 1 to 366 days.") and stores each one at the company target in one transaction under the company lock.

## Capabilities

Staff holds `people.attendance.self.view`. HR manages rules and allowances. People manager schedules direct reports and reviews their missed punches with Workflow access. Tenant Admin manages approval rules and reviews missed punches company-wide. Tenant Owner holds every human-facing Attendance permission. Payroll also holds the time read and punch corrections. See the [People upgrade notes](../workforce/README.md#upgrade-notes-for-people-roles) for coverage beyond direct reports.

| Capability | Opens |
| --- | --- |
| `people.attendance.self.view` | My attendance, self-clocking and own missed punches |
| `people.attendance.rules.manage` | Rules, shift templates, clocking locations |
| `people.attendance.roster.manage` | Rosters |
| `people.attendance.time.view` | Read clocked time and published shifts for payroll |
| `people.attendance.punches.manage` | Punches: see and correct another employee's punches. Payroll, Tenant Admin and Tenant Owner hold it |
| `people.attendance.adjustments.approve` | Attendance approvals and Workflow votes |
| `people.attendance.approval.manage` | Company missed-punch approval rules (`/workflow/approval-rules`) |
| `people.attendance.allowances.manage` | Allowance rules (PA3) |
| `people.attendance.clocks.manage` | Time clocks |
| `people.attendance.clock.record` | Nothing a person can open. The `people-time-clock` identity records punches with it; no role holds it |

## AI Connect

Attendance settings, time clock setup, roster planning and publication, adjustment requests and decisions, and self-clocking use shared operations in the browser and AI Connect. Use the Agent API catalog for their current input schemas. Each plan parses the fields its commit reads and echoes the row it would save (shift times, allowance values, roster date and value, request details) rather than only the company id; shift, location, allowance, time clock and roster-plan writes report `created` metadata so a later step can chain to the new record.

Use `people.attendance.self.clock` to clock in or out now, or `people.attendance.adjustment.submit` to report a missed punch. The self-clock operation takes the company, punch type, retry key and optional location. It uses the signed-in employee and the server's time. Use `people.attendance.punch.correct` to add, change or remove another employee's punch with a reason.

## What AI Connect reads

Each read answers what its page shows, with the same checks. The shared rules are in [Workforce](../workforce/README.md#ai-connect-reads-of-the-people-pages).

| Page | Read | Permission |
| --- | --- | --- |
| My attendance | `people.attendance.my.get` | `people.attendance.self.view` |
| Attendance adjustments | `people.attendance.adjustment.list` | `people.attendance.adjustments.approve` |
| Roster | `people.attendance.roster.get` | `people.attendance.roster.manage` |
| Punches | `people.attendance.punch.list` | `people.attendance.punches.manage` |
| Attendance settings: shifts, places, rules | `people.attendance.settings.get` | `people.attendance.rules.manage` |
| Attendance allowances | `people.attendance.allowance.list` | `people.attendance.allowances.manage` |

## Time clocks

A company has no time clocks until an administrator adds one on `/people/attendance/rules/clocks`, or asks their AI to. The page and AI Connect call the same operations: `people.attendance.time_clock.list`, `.create`, `.update`, `.switch` and `.replace_secret`. The secret is returned once, by the write that made it. The row keeps it sealed with `Settings::seal_owned`, so adding a clock needs `BILIBI_SETTINGS_KEY`; audit records only that it was replaced. A clock is switched off, never deleted.

A clock sends each punch to `https://<public site>/webhooks/people-time-clock` through Base Integration's inbound webhook boundary, so the public site of the tenant must be on. `src/clock_door.rs` checks the signature; `src/time_clocks.rs` records the punch.

```text
POST /webhooks/people-time-clock
X-Bilibi-Clock: 7
X-Bilibi-Timestamp: 1798075800
X-Bilibi-Signature: <hex>

{"id":"000123","employee_number":"E-0042","type":"in","occurred_at":"2026-12-24T08:30:00+08:00"}
```

- **Signature:** lowercase hex HMAC-SHA256 of `{clock id}.{timestamp}.` followed by the exact body bytes. The key is the secret text.
- **Timestamp:** the clock's own time in Unix seconds, at most 5 minutes from the server's.
- **Body:** exactly these four fields. `type` is `in`, `out`, `break_in` or `break_out`. `occurred_at` is when the punch happened, with a UTC offset; it may be long past (a clock that was offline) but not more than 5 minutes ahead.
- **`id`:** the clock's own id for the punch. The same id with the same facts is accepted again and recorded once, even after the employee has left or been renumbered; with different facts it is refused.
- **Order:** send punches in the order they happened, and do not move past one that got `503` or `404`.

| Answer | Meaning |
| --- | --- |
| `202` | Recorded, now or before |
| `403` | Refused; the same message will not be accepted. When the signature was right, the reason shows on the page and in `time_clock.list` |
| `503` | Not recorded for now; send the punch again with a new timestamp and signature |
| `404` | The public site is off; send the punch again once it is on |

The boundary acts as the named identity `people-time-clock`, which holds only `people.attendance.clock.record`: it is no account or employee and can read, approve or change nothing else. The recorder accepts that identity alone, so a person's grant of the key opens nothing. The company comes from the clock, never from the message, and the employee is the one with that number who is working, or who has since left with an employment end date on or after the punch's local date in the attendance time zone, and no start date after it (`Workforce::employee_id_by_number_on`). A punch is placed at the clock's clocking location while that location is active, so the location rule asks it for no coordinates. A tenant administrator can stop every clock by denying the identity its capability.

## Self-service seam

`self_days` uses Workforce's `authorize_self` and the returned `SelfEmployee.employee_id`. Workforce re-proves the account through Base Authentication on each call and resolves its Person to a working employment in the requested company. An account unlinked between calls is refused even when a caller retains an earlier scope. PW1 owns this proof and the employment lock used by self-service writes.

## Database

`migrations/001-core.sql`, applied as `people-attendance-001-core`: `people_attendance_daily_summaries` (one row per company, employee and local date; status check; `(company_id, employee_id, on_date)` unique), `people_attendance_clock_facts` (`(company_id, source, event_key)` unique; type check; coordinates both or neither; `day_id` and `clocking_location_id` restrict deletes), `people_attendance_shift_definitions` (`(company_id, code)` unique; status and span checks) and `people_attendance_clocking_locations` (`(company_id, code)` unique; point, radius and status checks). `employee_id` is the employment id (`people_workforce_employments.id`), kept as a plain column as Bilimbi keeps it, because facts outlive an employment's working status; every table references `companies (tenant_id, id)`. Instants are UTC `timestamptz`, bound and read as RFC 3339 text, and dates as ISO text: the workspace's `tokio-postgres` has no date or time feature, and a Domain must not turn one on. Coordinates are `numeric(9,6)` through `rust_decimal`.

`migrations/005-time-clocks.sql` adds `people_attendance_time_clocks` (`(company_id, name)` unique; the sealed `secret`; the last refusal) and a clock fact's `time_clock_id` and `time_clock_employee_number`, empty for every other source: the first gives a clock its last punch, the second recognises a repeat.

`migrations/006-workflow.sql`, applied as `people-attendance-006-workflow`, adds `decided_by_name`, `approval_request`, `approval_pending` and `approval_round` to `people_attendance_corrections`. Status may be `recorded`. A recorded row stores its clock event, names the same account as requester and decider, and has no Workflow round.

`migrations/007-worked-minutes.sql` corrects existing day summaries from their ordered punches. It preserves shift length decisions made when the punches were recorded and leaves clock facts and payroll entries untouched.

`migrations/010-split-shift-days.sql` marks a split-shift exception ready for review when every shift is complete and within the company's maximum at upgrade, so [hours into pay](../payroll/README.md#pay-for-hours-or-days) accepts it. Earlier versions measured such a day from its first clock-in to its last clock-out. A day with one shift keeps its exception.

## Walkthrough

Run these on the same disposable database, with `BILIBI_SETTINGS_KEY` set for the third:

```sh
BILIBI_ENV=development cargo run -p bilibi-people-walkthrough
BILIBI_ENV=development cargo run -p bilibi-people-walkthrough --bin attendance
BILIBI_ENV=development cargo run -p bilibi-people-walkthrough -- time-clocks
```

The first binary creates the employments. The second proves attendance: the rules with their refusals, shift templates and clocking locations added and retired, clock facts recorded for Sam Staff (replay, conflict, a cross-midnight close, a clock-out past the maximum length, a lone clock-out, the location rule against HQ before and after it is retired), the days as the operator and as `staff@example.test` see them, rapid same-direction self-clock deduplication, and PostgreSQL refusing what the facade never attempts. The queued-write proof holds the company lock while a clock or shift creation waits, then commits a location requirement or revoked grant. Both waiting calls refuse and leave no fact or template. It also unlinks the employee account through Core User, refuses a self-read with its earlier scope, then restores the link. Finally, it holds every other pool connection and proves a clock write and self-read can finish with one connection available.

`cargo run -p bilibi-people-walkthrough -- punch-corrections`, on a separate empty database, proves the Punches page: the missing punch it names, adding, changing and removing with a reason, the kept originals, a resent clock punch, a night shift, the request key and the own-punch refusal.

The third proves time clocks: setup by its own grant, a signed punch, its repeat, the refusals (signature, clock time, unknown employee, reused id, a clock switched off, a replaced secret, another tenant, a person's scope) and that neither the row nor the audit trail holds the secret.

`migrations/011-punch-changes.sql`, applied as `people-attendance-011-punch-changes`, adds `people_attendance_punch_changes` (`(company_id, request_key)` unique; the reason and who made it) and the two clock fact columns that name the change which added or removed a punch. Existing punches keep both empty and count as before. A new query that reads clock facts to project a day, pay time or route a punch leaves out rows with `removed_by_change_id`.

## Dependencies

`base/agent_api`, `base/audit`, `base/authz`, `base/database`, `base/datetime`, `base/integration`, `base/menu`, `base/module_registry`, `base/party_ids`, `base/principal_directory`, `base/public`, `base/settings`, `base/system`, `base/tenancy`, `base/ui`, `base/workflow`, `core/company`, `core/currency`, `people/settings`, `people/workforce`; the Cargo manifest lists the same edges (Core account identity is proven through Workforce, so attendance needs no direct `core/user` edge).

## Roster planning and publication

Use `plan_roster_entry(scope, company, employee, date, RosterValue)` to plan a shift, rest day or removal (`Shift(id)`, `Rest`, `None`). Planning requires `people.attendance.roster.manage` and a working employee within the planner’s reach. Any shift submission requires an active template. Resubmitting an unchanged active entry or clearing an empty day makes no change. Clearing an unpublished entry deletes it immediately. Clearing a published entry keeps its published value until publication.

`publish_roster(scope, company, from, to)` publishes every pending entry within the planner’s reach in the inclusive period, which must span 1 to 31 days. It returns the count, increments an existing publication's revision, applies removals and records `people.attendance.roster_published`, including when the count is zero. Company-wide planners may publish stored entries after an employee or shift becomes inactive. Team planners can only publish current working reports’ entries.

`roster(scope, company, from, days, query)` requires the same capability. It returns dates, at most 200 working employees, all templates, their entries and the planner’s pending entry count for the whole period. Search matches employee names and numbers without case sensitivity. Employees sort by name then number. `truncated` reports that more employees matched, while `RosterEntry::pending()` compares working and published values. Entries are a vector keyed by their `employee_id` and `on_date` fields.

Publication saves the shift code, name, hours, break and attendance time zone together. Editing a template changes drafts only. Publishing another day leaves previously published shifts alone. Migration `people-attendance-009-published-shifts` saves the template and zone visible at upgrade for each published shift, even when a different draft is pending. Earlier values overwritten before upgrade cannot be recovered from the roster.

`self_roster(scope, company, from, days)` requires `people.attendance.self.view` and resolves the linked working employee on every call. It shows only published values, with the shift code, name, local times and break length in minutes. A break window counts for its full duration, including across midnight. The My attendance page requests `SELF_ROSTER_DAYS` (14); the service accepts the reference's 1 to 31 days. Draft changes and pending removals leave that employee view unchanged until published.

## Missing-punch requests and self-clocking

`submit_adjustment(scope, company, &NewAdjustment)` takes a page-minted `request_key`, an `In` or `Out` event, a local date/time string and a reason. It refuses impersonation, resolves and locks the signed-in employee through Workforce's `lock_self_employee`, then rechecks `people.attendance.self.view`. The local time must exist in the attendance time zone, fall within the adjustment window (today counts) and be at or before now. For a repeated time, My attendance offers the first and second occurrences with their UTC offsets. Supply the matching offset in `local_at` through AI Connect. A skipped time cannot identify a punch. A reason is required and limited to 500 characters; a request key is 1 to 160 bytes.

For an unmatched break, pass `BreakIn` or `BreakOut` to the same operation. Migration `people-attendance-008-break-corrections` admits both values and keeps existing decisions and clock facts.

When the company has no published **Attendance adjustment** rule (`people.attendance.adjustment`) in **Approval rules** (`/workflow/approval-rules`), `submit_adjustment` records the missed punch in one step (`status = 'recorded'`, `decided_by_name` from `PrincipalDirectory`), ingests one `adjustment` clock fact (`request:<id>`, exempt from clocking-location coordinates) and recomputes the day once in the same transaction (`people.attendance.adjustment_recorded`). When a rule is published, `submit_adjustment` saves `status = 'pending'` and opens a Base Workflow approval round (`people.attendance.adjustment`). Withdrawing the rule leaves active Workflow rounds under their submitted policy.

A matching company/request key returns the existing record when employee, event type and proposed instant match. A changed payload is `RequestKeyConflict`. Another pending, recorded or approved record for the same employee, event type and instant is `DuplicateRequest`. Cancelled and rejected requests permit a fresh submission with another key.

`cancel_adjustment(scope, company, id)` takes the same self-service lock, refuses impersonation, and recalls the awaiting Workflow round when the signed-in initiator cancels their pending request. Decisions, multi-step routing and recalls run through Base Workflow (`people.attendance.adjustment.decide`, `people.attendance.adjustment.recall`, `people.attendance.adjustment.rules`). Workflow refuses both the requester and an account currently linked to the subject employee; rejection requires a reason. Reading and recalling an adjustment approval follows the same employee-link rule as Claims: the account must be currently linked to the request's employee, and recall re-proves that link under the employment lock.

Approval proves the employee is still working and ingests the proposed instant through the existing clock projection inside the deciding transaction. Its source is `adjustment`, its event key `request:<id>`, and its actor the approver. Direct missed punches and approved adjustments are exempt from the location requirement. Decisions record `people.attendance.adjustment_approved` or `people.attendance.adjustment_rejected` with the request, employee, event type, proposed instant and applied event ID.

`self_adjustments(scope, company)` returns the linked employee's 20 newest requests. `pending_adjustments(scope, company)` requires the approval capability and returns the 200 oldest proposed times within the approver’s reach, with names read through Workforce. Requests keep their history when an employee stops working; an unavailable current name is `None`.

`self_clock(scope, company, type, key, latitude, longitude)` accepts only `In` or `Out`. It requires a linked working employee, `people.attendance.self.view` and enabled self-clocking. It accepts interactive browser, API and AI Connect calls and refuses impersonation and background jobs. It uses source `web` and the server's current instant; its coordinates follow normal clock ingestion and the company's location rule. Replaying a key re-proves the signed-in employee and returns the recorded event with its original instant when the employee, type and actor match; different facts refuse rather than changing the earlier event. Under the employee lock, when the employee's latest punch is already the same direction (`In` or `Out`) and at most 10 seconds old, `self_clock` returns that existing event without recording a second fact even under a new key; an opposite-direction punch still records a new fact.

## Allowance rules

Payroll reads the company-defined versions through `list_allowance_rules(scope, company)`, with no attendance capability required. Results include active and retired versions, sorted by code, newest effective start, then ID. `get_allowance_rule(scope, company, id)` reads one version. Neither read calculates or pays an allowance.

`create_allowance_rule(scope, company, &NewAllowanceRule)`, `end_allowance_rule(scope, company, id, until)` and `retire_allowance_rule(scope, company, id)` require `people.attendance.allowances.manage`. Codes and names use the shift template's validation. A unit is 1 to 32 characters, begins with a letter and otherwise uses letters, digits, `_`, `.` or `-`. Currency is a company-supplied three-letter code, trimmed and uppercased. Values are positive decimals per unit, stored as `numeric(14,4)`. A value with more than four decimal places (ADR 48's unit price rule) or ten integer digits is refused before SQL, never rounded.

Effective dates are inclusive. A later version automatically ends an earlier active open version on the previous day. Any remaining active overlap refuses the whole transaction, including that automatic end and its audit action. A company/code/start date remains unique after retirement. An explicit end must precede the stored end, if present, and cannot precede the start. Ending a version, including an automatic end, records `people.attendance.allowance_rule_ended`. Retirement preserves the version and its dates for history.

All PA2 writes hold the writable company lock before their own rows and recheck their capability after acquiring it. Self writes also hold and re-prove the employment lock. Every inserted, updated or deleted row passes through `MutationBoundary`; audit actions use Base Audit on the same transaction. Migrations `people-attendance-002-rosters-adjustments` and `people-attendance-003-allowance-rules` add roster entries, corrections and allowance policies. Public date fields are ISO text and instant fields RFC 3339 text; input dates use `jiff::civil::Date`.

Run PA2's executable proof after the default People walkthrough has created its employments:

```sh
BILIBI_ENV=development cargo run -p bilibi-people-walkthrough --bin attendance-workflows
```

It proves draft visibility and publication/removal, search and period bounds, retired shifts, direct recording of a missed punch when no approval rule is published, request replay/conflict/duplicates/window/future refusals, approval and rejection, self-approval refusal, cancellation, location enforcement with adjustment exemption, allowance version closure/overlap/retirement/end refusals, revoked grants and account unlinking with an earlier scope, the five audit action kinds and PostgreSQL check constraints. PA3 owns the remaining settings pages and their browser parity checks.

## Rosters and attendance approvals

`/people/attendance/rosters` lets a roster planner choose a company, search employees and plan seven days from a chosen date. Drafts stay private until **Publish week** is confirmed. Publishing includes every unpublished change within the planner’s reach for that week, including employees hidden by search.

`/people/attendance/approvals` shows the 200 oldest pending adjustment requests within the approver’s reach for a chosen company (omitting the company selector when only one company is available) and links each row to `/workflow/approvals/{request}` for independent review. When the list is empty and approval is off, the page says “Approval is off for new missed punches.” An empty list offers **Approval rules** to an account that can manage the missed-punch rule and open Workflow approvals.

Both pages use shared FlexTables and recheck company access before each write. The Attendance facade checks permission again under the company lock.

For a disposable browser proof, run `DATABASE_URL=… BILIBI_ENV=development cargo run -p bilibi-people-walkthrough --bin attendance-pages`, then start `bilibi-web run` against that database. Sign in as `manager@example.test` with the Platform walkthrough password. Search for `PA5-002`: one employee is shown while the pending count remains two. Confirm Publish week to release both drafts. Attendance approvals starts with three requests; the manager can decide the staff requests, and `admin@example.test` can decide the manager request independently. `viewer@example.test` cannot open either page.

**History** in the title row lists the roster changes, or the missing-punch requests and decisions, of the same employees as the page. That includes requests already decided. On Correct punches it covers the chosen day.

## My attendance

Open `/people/attendance/my` to clock in or out, see your recent days and upcoming shifts, or record a missed punch. The page requires `people.attendance.self.view` and a desk in the selected workplace and a working employment linked to your Person there. Switch desks in the top bar to change workplace.

When self-clocking is enabled, Clock in and Clock out record the server’s current time. If the company requires a clocking location, the shared `LocationAction` control asks the browser for a position. Permission, connection and geofence refusals explain how to retry or record a missed punch. Impersonated accounts cannot clock.

Recent days shows the latest 31 recorded days. A closed shift with an unmatched break names the missing punch. Use the missed punch form to supply it. The correction must complete the break within that shift, including after midnight. Approval checks again in case a device has since supplied the missing punch. Upcoming shifts shows only published entries for the next 14 days, including rest days. Missed punches shows your latest 20 records, their status and note. When a company approval rule is on, that list is titled Adjustment requests. All three lists use `ListState`, `ListColumns` and `FlexTable` with column selection, reorder and compact rows; Bilimbi does not sort or paginate these lists.

When no Attendance adjustment rule is published, the form is titled Record a missed punch and the button is Record punch. When a rule is published, the form is titled Request an adjustment and the button is Submit request. Choose Clock in, Clock out, Break in or Break out, enter the missed time in the company’s attendance time zone, and give a reason. A successful submission clears the form and mints a new request key. Refused submissions keep the entered values. A pending request can be cancelled after a confirmation; the server holds the selected request until confirmation or dismissal. When approval is on, an account that cannot approve missed punches sees who can.

Every event refreshes the account’s current employment and company rules. Every write checks the self-service permission again before calling Attendance, which rechecks it under the company and employment locks. Revoking access or unlinking the account withdraws the page’s records and controls on the next event.

For the PA4 browser proof, run the main People walkthrough on a disposable database, then:

```sh
BILIBI_ENV=development cargo run -p bilibi-people-walkthrough --bin my-attendance -- seed
```

Sign in as `manager@example.test` with the Platform fixture password. The page shows 31 of 32 recorded days, a shift and a rest day, and a recorded missed punch. A draft replacement and the published shift on day 15 stay outside this view. Run the same binary with `off`, `location` or `on` to change clocking policy; `revoke` and `restore` change the manager’s self-service grant. `unlink` and `link` change the manager’s account link; `link-staff` links the staff account for the empty-state proof. Account link changes end the affected account’s sessions, so sign in again afterwards.

**History** in the title row lists what happened to your own missing-punch requests.

## Attendance settings pages

Open **People → Settings → Attendance rules** to select a company and save its five clocking rules. The Shift templates and Clocking locations tabs let you add, retire and reactivate records. The Allowance rules tab appears when you may manage allowances for the selected company; its history includes retired versions and offers End and Retire for active versions. The Time clocks tab appears when you may set up time clocks: add a clock, copy its address, Clock ID and one-time secret, switch it on or off, replace its secret, and see its last punch and last refusal.

The routes are `/people/attendance/rules` and, under it, `/shifts`, `/locations`, `/allowances` and `/clocks`. Tabs use shared patch navigation and keep the company selection. Lists use `FlexTable` with `ListState` and `ListColumns`, including column arrangement and compact rows. Retire, reactivate and end actions hold the selected record and date on the server until confirmation. Every write checks the current company permission before calling the facade, which checks again under its mutation lock. Invalid forms keep entered values and show Bilimbi's refusal messages.

For a disposable browser proof, run `DATABASE_URL=… BILIBI_ENV=development cargo run -p bilibi-people-walkthrough --bin attendance-settings -- seed`. The manager can use all four pages; the linked contractor can use rules, shifts and locations only. The binary also accepts `revoke` and `restore` for a connected manager session, and `archive-company-two` to archive the second company through Core while its form is open. Use it only against a disposable database.

**History** in the title row lists the changes to the records of the open tab, for whoever may manage them. A time clock's secret is never recorded.
