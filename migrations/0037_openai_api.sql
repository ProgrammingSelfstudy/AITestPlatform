-- OpenAI API：服务端角色、调用账本、每月上限。
-- Key 不进库：只在服务端本机文件里（规则 2）。金额单位是「百万分之一美元」。

create table server_roles (
    id                  uuid        primary key default gen_random_uuid(),
    name                text        not null check (char_length(name) between 1 and 60),
    -- 服务端角色只做纯文本发言；执行员要连手机，只能在节点上
    slot                text        not null check (slot in ('planner', 'case_writer', 'judge')),
    model               text        not null check (char_length(model) between 1 and 100),
    effort              text        check (char_length(effort) between 1 and 20),
    -- 每百万 token 的价格，由管理员按官网填写；用来估算费用和卡上限
    input_price_micro   bigint      not null check (input_price_micro > 0),
    output_price_micro  bigint      not null check (output_price_micro > 0),
    max_output_tokens   integer     not null check (max_output_tokens between 256 and 32000),
    check_status        text        not null default 'unchecked' check (check_status in ('unchecked', 'ok', 'auth_failed', 'quota_exhausted', 'failed')),
    check_detail        text        not null default '',
    checked_at          timestamptz,
    deleted_at          timestamptz,
    created_at          timestamptz not null default clock_timestamp()
);
create unique index server_roles_name_idx on server_roles (name) where deleted_at is null;

create table api_usage (
    id             uuid        primary key default gen_random_uuid(),
    user_id        uuid        not null references users(id),
    role_id        uuid        not null references server_roles(id),
    -- 哪个群花的（群表在后面的迁移里建）
    group_id       uuid,
    model          text        not null,
    -- 发请求前按最坏情况预留；cost_micro 为空（进行中或说不清花没花）时按预留数算进上限
    reserved_micro bigint      not null check (reserved_micro >= 0),
    cost_micro     bigint      check (cost_micro >= 0),
    input_tokens   bigint,
    output_tokens  bigint,
    status         text        not null default 'reserved' check (status in ('reserved', 'done', 'failed', 'unknown')),
    error          text        not null default '',
    created_at     timestamptz not null default clock_timestamp()
);
create index api_usage_month_idx on api_usage (created_at);
create index api_usage_group_idx on api_usage (group_id);

-- 全平台每月上限。0 = 还没设，不允许调用
create table openai_settings (
    only_row           boolean     primary key default true check (only_row),
    monthly_cap_micro  bigint      not null default 0 check (monthly_cap_micro >= 0)
);
insert into openai_settings default values;
