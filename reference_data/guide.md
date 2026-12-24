Use these operations to inspect and maintain a company's People reference entries, aliases, and calendar exceptions.

## List reference entries

Call `people.reference_data.entry.list` with `company_id` to see a company's active reference entries. Pass `kind` (for example `"employment_type"`) to narrow to one kind, `include_inactive: true` to include inactive rows, and optional `page` / `page_size` (1–100, default 50).

For `employment_type`, a brand-new company starts with three built-in starter choices (`full_time`, `part_time`, `contract`) shown with `starter: true` and `id: null`. They are accepted by `people.workforce.employment.create` without creating rows first. Adding a company entry with the same code replaces the starter (and an inactive company entry suppresses it).

Each entry carries its aliases. `people.reference_data.exception.list` lists the calendar exceptions, optionally between `from` and `to`.

## Create entries, aliases, and calendar exceptions

- `people.reference_data.entry.create`: add a company reference entry (`company_id`, `kind`, `code`, `label`). To add a custom employment type and immediately employ someone with it, include `people.reference_data.entry.create` (`kind: "employment_type"`) and `people.workforce.employment.create` in the same plan.
- `people.reference_data.alias.add`: add another label (`company_id`, `entry_id`, `label`) for an existing entry, or pass `entry_id: {"$ref": "N.id"}` pointing to an earlier `people.reference_data.entry.create` step in the same plan.
- `people.reference_data.exception.create`: record a company calendar exception (`company_id`, `on_date` as `YYYY-MM-DD`, `label`).

## Refusals

Listing entries requires `people.references.view` and access to the target company. Writes require `people.references.manage` and refuse archived companies, blank or overlong fields, and duplicate codes or labels at plan time as well as commit.
