-- 群聊改造第 5 步：组长分工（出用例接到现有逐条生成和评审复核）。
create table group_tasks (
    id          uuid        primary key default gen_random_uuid(),
    group_id    uuid        not null references groups(id) on delete cascade,
    -- 群内编号，给模型和人引用
    no          integer     not null check (no >= 1),
    assignee    uuid        references group_members(id) on delete set null,
    assigned_by uuid        references group_members(id) on delete set null,
    action_id   uuid        references group_actions(id) on delete set null,
    -- cases 出用例（平台排成生成请求）；other 其他事项（成员自己交差）
    kind        text        not null check (kind in ('cases', 'other')),
    title       text        not null check (char_length(title) between 1 and 1000),
    req_codes   text[]      not null default '{}',
    -- open 待办（出用例：还没开始）；running 生成中；done 完成；failed 没做成
    status      text        not null default 'open' check (status in ('open', 'running', 'done', 'failed')),
    request_id  uuid        references casegen_requests(id) on delete set null,
    result      text        not null default '' check (char_length(result) <= 2000),
    created_at  timestamptz not null default clock_timestamp(),
    finished_at timestamptz,
    unique (group_id, no)
);

alter table groups add column budget_casegen integer not null default 0 check (budget_casegen >= 0);
alter table groups add column used_casegen integer not null default 0 check (used_casegen >= 0);

-- 生成请求的分工范围和模块档案里已确认的事实（页面发起的请求为空）
alter table casegen_requests add column focus text not null default '' check (char_length(focus) <= 8000);

alter table group_actions drop constraint group_actions_kind_check;
alter table group_actions add constraint group_actions_kind_check check (kind in (
    'create_module', 'generate_cases', 'run_tests',
    'ask_chairman', 'rebut', 'rule', 'escalate', 'update_dossier',
    'request_walkthrough', 'assign', 'report', 'read_req', 'search_chat', 'close_stage',
    'finish_task', 'read_case'));
