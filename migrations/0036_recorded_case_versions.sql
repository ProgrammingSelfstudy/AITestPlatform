-- 录制用例的历史版本：同一编号再次保存（覆盖）前，把旧版本原样存一份，误覆盖时可以恢复。
create table recorded_case_versions (
  id uuid primary key default gen_random_uuid(),
  recorded_case_id uuid not null references recorded_cases(id) on delete cascade,
  version integer not null,
  title text not null,
  preconditions jsonb not null,
  steps jsonb not null,
  expected jsonb not null,
  script text not null,
  start_state text not null,
  saved_by uuid references users(id),
  saved_at timestamptz not null,
  unique (recorded_case_id, version)
);
