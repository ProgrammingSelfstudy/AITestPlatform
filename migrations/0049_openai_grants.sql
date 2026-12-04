-- 节点经服务端调用 OpenAI：授权记录、任务费用上限。金额单位是「百万分之一美元」。

-- 每个任务在 OpenAI 上最多花多少，默认 20 美元
alter table tasks add column openai_cap_micro bigint not null default 20000000 check (openai_cap_micro > 0);

-- 服务端派活给节点时发一条授权；节点只能凭进行中的授权调用。用哪个角色（模型、价格、输出上限）、记在谁名下都在这里定
create table openai_grants (
    id          uuid        primary key default gen_random_uuid(),
    node_id     uuid        not null references nodes(id) on delete cascade,
    user_id     uuid        not null references users(id),
    role_id     uuid        not null references server_roles(id),
    -- 测试任务的授权：上限用任务的，同一任务的多个授权合起来算
    task_id     uuid        references tasks(id) on delete cascade,
    -- 不属于测试任务的工作（生成用例、管理员问答等）用这个上限
    cap_micro   bigint      not null check (cap_micro > 0),
    expires_at  timestamptz not null,
    closed_at   timestamptz,
    created_at  timestamptz not null default clock_timestamp()
);

-- 账本不跟着授权或任务一起删
alter table api_usage add column grant_id uuid references openai_grants(id) on delete set null;
alter table api_usage add column task_id uuid;
create index api_usage_task_idx on api_usage (task_id);
create index api_usage_grant_idx on api_usage (grant_id);
