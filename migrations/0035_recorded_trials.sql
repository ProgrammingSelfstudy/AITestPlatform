-- 录制用例和试跑。
-- 录制用例：人在录制页面上点手机录下来的用例和 pytest 脚本。脚本里只有占位符 {{account.xxx}}，不含任何凭证。
-- 试跑：在发起人自己节点的一台手机上跑一次录制用例的脚本（规则 9），可以带一个账号：
--   账号只在节点运行时注入（规则 2），页面只看到昵称。
--   试跑自己占用账号（记在试跑行上，账号状态标 leased），不走 AI 执行的租约表：
--   主账号池只借 idle 的账号，所以两边不会同时用同一个账号。

create table recorded_cases (
  id uuid primary key default gen_random_uuid(),
  project_id uuid not null references projects(id),
  -- 和 pytest 插件认的用例号一致
  code text not null check (code ~ '^TC-[A-Za-z0-9][A-Za-z0-9-]{0,63}$'),
  title text not null check (char_length(title) between 1 and 200),
  preconditions jsonb not null default '[]'::jsonb check (jsonb_typeof(preconditions) = 'array'),
  steps jsonb not null default '[]'::jsonb check (jsonb_typeof(steps) = 'array'),
  expected jsonb not null default '[]'::jsonb check (jsonb_typeof(expected) = 'array'),
  script text not null check (char_length(script) between 1 and 200000),
  -- 试跑前手机的起始状态：logged_in = setup 先用试跑的账号登录；logged_out = 先退出到欢迎页（登录类用例）；
  -- any = 不处理登录，从手机当前状态开始
  start_state text not null default 'logged_in' check (start_state in ('logged_in', 'logged_out', 'any')),
  version integer not null default 1 check (version >= 1),
  created_by uuid references users(id),
  updated_by uuid references users(id),
  created_at timestamptz not null default clock_timestamp(),
  updated_at timestamptz not null default clock_timestamp(),
  unique (project_id, code)
);

create table trial_runs (
  id uuid primary key default gen_random_uuid(),
  recorded_case_id uuid not null references recorded_cases(id) on delete cascade,
  -- 排队时的脚本快照：排队后再改用例，不影响这次试跑跑的内容
  case_version integer not null,
  script text not null,
  start_state text not null check (start_state in ('logged_in', 'logged_out', 'any')),
  node_id uuid not null references nodes(id),
  serial text not null check (char_length(serial) between 1 and 128),
  -- 账号：none 不用账号；identity 按用户类型自动选一个；account 指定某个账号
  account_mode text not null check (account_mode in ('none', 'identity', 'account')),
  account_identity text,
  account_id uuid references test_accounts(id),
  -- 领取时实际占用的账号；held = 现在还占着（账号状态是 leased）
  leased_account_id uuid references test_accounts(id),
  account_held boolean not null default false,
  credentials_fetched_at timestamptz,
  status text not null default 'queued' check (status in ('queued', 'running', 'passed', 'failed', 'error', 'cancelled')),
  detail text not null default '' check (char_length(detail) <= 2000),
  output text not null default '' check (char_length(output) <= 20000),
  duration_ms integer check (duration_ms >= 0),
  requested_by uuid references users(id),
  requested_at timestamptz not null default clock_timestamp(),
  claimed_at timestamptz,
  finished_at timestamptz,
  check (account_mode <> 'identity' or account_identity is not null),
  check (account_mode <> 'account' or account_id is not null),
  check (not account_held or leased_account_id is not null)
);

-- 同一台手机同一时间只跑一个试跑
create unique index trial_runs_device_lock on trial_runs (node_id, serial) where status = 'running';
create index trial_runs_queue_idx on trial_runs (node_id, requested_at) where status = 'queued';
create index trial_runs_case_idx on trial_runs (recorded_case_id, requested_at desc);
