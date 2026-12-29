# Payroll runs

Payroll turns a period's pay definitions and attested contributions into a frozen calculation that may need independent approval. Use `company_id` on payroll operations. Workflow rule changes use `company` and decisions identify a request. For text reviews, commit the unchanged operations with the `request_key` from the preview. For cards, let the person approve the checked entries in the card.

## 1. Set up the company

1. `people.payroll.settings.replace` with a country identifier and the currency codes this company pays in.
2. `people.payroll.classification.create` for each group of pay items (for example basic pay, allowances, deductions).
3. `people.payroll.item.create` for each pay item: a classification, a currency, a fixed rate and effective dates.
4. `people.payroll.period.create` for each pay window. Periods cannot overlap, and the pay date is on or after the window end.
5. Map Leave, Claims and Attendance sources to pay items with `people.payroll.mapping.create` and `people.payroll.attendance_mapping.create`.

`people.payroll.setup.get` shows all of this in one call, with the ids the next steps need. Definitions are append-only. Add a new version with new effective dates instead of editing an old one.

## 2. Create the run

`people.payroll.run.create` (the same operation as `people.payroll.run.freeze`) freezes one period and one currency. Its plan shows the period and the country it will freeze, and refuses an unknown period, an unconfigured currency or a period that already has a run in that currency. The frozen run keeps the definitions that were effective then, so later setup changes never rewrite it.

Find the runs you already have with `people.payroll.run.list`, and read one with `people.payroll.run.get`. Each shows its period, currency and whether it is locked.

## 2b. Give one employee their own rate

`people.payroll.employee_rate.create` sets one employee's rate for one pay item over an effective range; `people.payroll.employee_rate.list` shows the history. A run uses the employee's rate in force on each contribution's date instead of the item's, so a salary is a rate, not a unit quantity. A later rate closes an open-ended earlier one the day before it starts; other overlaps are refused, and a later rate never changes a run that was already created.

## 3. Record contributions

Use `people.payroll.run.add_time` for up to 100 employees at once. Supply `company_id`, `run_id`, an hourly or daily `item_id` from the run, `employee_ids` from the employee directory and a `basis` of `clock_hours`, `clock_days`, `roster_hours` or `roster_days`. Choose any frozen version of the item code. Payroll uses the version for each work date. The preview shows the source, minutes, rate and earnings for each new day and the total. If the time changes, preview it again before committing. Already added days do not pay twice. When punches stop a day being paid, the refusal carries `punch_employee_id` and `punch_date`. Read that day with `people.attendance.punch.list`, ask what the right punch was, correct it with `people.attendance.punch.correct` and preview again.

Use `basis` for the period and optionally supply `alternate_days` to switch sources on specific dates. For example, with `clock_hours`, `"alternate_days":[{"employee_id":42,"date":"2040-03-10"}]` uses the published shift on 10 March for employee 42 and clocked hours elsewhere. With a roster basis the same entry uses punches. Each entry must name a selected employee and an eligible date with time from the other source. Use each pair once. The pay item and hourly or daily basis apply to both sources.

`people.payroll.run.intake` records one earning, deduction or employer contribution for an employment id against a frozen pay item. `people.payroll.run.intake_mapped` picks the item from a frozen Leave or Claims mapping, and `people.payroll.run.intake_attendance` earns at the rate of a frozen Attendance allowance mapping. Use a stable `source_key` per fact. Repeating the same key and facts returns the original row. Payroll reserves `time:<employee ID>:<YYYY-MM-DD>` for time imports. The date must fall inside the period and the item's effective dates, and the employee must have been eligible to work in the company on that date.

## 4. Lock and finish a run

1. `people.payroll.run.lock` locks the setup permanently. You can add contributions until calculation.
2. Check rates, amounts, employee totals and `missing_pay` with `people.payroll.run.get`. If `epf_required` lists employees, ask which EPF wages to use for each one. Supply `epf_choices` as an array of objects with `employee_id` and `choice` (`monthly` for the full minimum or `actual` for eligible wages). Include the same answers in the preview and commit.
3. Preview `people.payroll.run.calculate` after adding at least one contribution. When `requires_approval` is false, this finishes the run in your name. Otherwise it submits the run to Workflow. If the amounts or the rule change, preview again.
4. Read `people.payroll.run.get` for the decision or pending `approval_request`. Use Workflow’s offered `people.payroll.run.decide` operation to approve or reject. The reviewer must have payroll approval permission and must not have created, locked, calculated or contributed to the run.

Manage company rules with `people.payroll.run.rules`. Withdrawing a rule leaves pending requests open. Use `people.payroll.run.recall` to take back a waiting request.

## 5. Payslips and reports

For a finished or approved run, `people.payroll.payslip.generate` creates one employee's payslip PDF and `people.payroll.report.generate` creates the whole run's report. Both reserve the document in the plan, then link it to the run on commit.

## Statutory contributions

As a payroll manager, use `people.payroll.setup.get` to see the company’s `schedule` and `contribution_choices`. For Malaysia and MYR, use `people.payroll.schedule.set` with `company_id` and a profile key as `choice`. Add `employee_id` for an employee exception. For a pay item use `item_id` and a basis key instead. An empty choice removes an exception or returns the company to manual contributions.

For an existing manual contribution item, use `setting: "manual_share"`, its `item_id` and the scheme key as `choice`. The mapping follows that item code across dated versions. Payroll checks the employee’s frozen coverage before accepting a manual share. Use `setting: "participation"` with `employee_id` and the recorded `effective_on` date for LINDUNG 24 Jam. Use the PERKESO-confirmed choice `opt_out`, `other_employer` or `this_employer`. An empty choice removes that dated entry.

Confirm eligibility and check overtime, annual bonuses and exclusions before freezing. Unmarked earnings count as ordinary wages. The published tables cover full MYR calendar months from October 2025 through May 2028. Check the contribution schedule in the preview of `people.payroll.run.create` or `people.payroll.run.freeze`. If the reviewed setup changed, preview again. The calculation preview includes employee and employer shares. Read `statutory` from `people.payroll.run.get` for each employee’s wage bases and amounts.
