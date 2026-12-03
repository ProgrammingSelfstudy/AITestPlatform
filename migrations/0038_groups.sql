-- 模块群聊（群聊改造第 1 步）：群、成员、消息、动作、档案、阶段纪要、个人笔记。
-- 群聊全量存库，但永远不整段喂给模型（输入包由后续步骤拼装）。
-- 老的 admin_messages / admin_proposals 保留不动（旧接口兼容一阵），本迁移把它们复制进群表，id 原样沿用。

create table groups (
    id              uuid        primary key default gen_random_uuid(),
    project_id      uuid        not null references projects(id) on delete cascade,
    -- 为空 = 项目级「总监群」；有值 = 这个模块自己的群，模块删除时群一起删
    module_id       uuid        references modules(id) on delete cascade,
    -- 建群人：群里 AI 发言用建群人的节点和额度（规则 9）；OpenAI API 来源按发起人记账
    creator_user_id uuid        not null references users(id),
    stage           text        not null default 'discover'
        check (stage in ('discover', 'walkthrough', 'questions', 'assign', 'review', 'approve', 'execute', 'report')),
    status          text        not null default 'active' check (status in ('active', 'paused', 'stopped')),
    -- 停住的原因（预算到上限、等主席回答、节点断线、额度用完…），给人看
    pause_reason    text        not null default '' check (char_length(pause_reason) <= 600),
    -- 预算：到上限就停，不自动加（0 = 还没设，不自动推进）
    budget_turns        integer not null default 0 check (budget_turns >= 0),
    used_turns          integer not null default 0 check (used_turns >= 0),
    budget_walkthroughs integer not null default 0 check (budget_walkthroughs >= 0),
    used_walkthroughs   integer not null default 0 check (used_walkthroughs >= 0),
    -- OpenAI API 的费用上限（百万分之一美元）；已花的从 api_usage 按 group_id 汇总
    budget_api_micro    bigint  not null default 0 check (budget_api_micro >= 0),
    created_at      timestamptz not null default clock_timestamp()
);
create unique index groups_module_idx on groups (module_id) where module_id is not null;
create unique index groups_project_idx on groups (project_id) where module_id is null;

-- api_usage.group_id 之前只是个 uuid，现在补上外键；群删除后账本保留，只清掉关联
alter table api_usage add constraint api_usage_group_fk foreign key (group_id) references groups(id) on delete set null;

create table group_members (
    id            uuid        primary key default gen_random_uuid(),
    group_id      uuid        not null references groups(id) on delete cascade,
    kind          text        not null check (kind in ('human', 'ai')),
    -- 人：对应哪个用户（主席或其他参与者）
    user_id       uuid        references users(id),
    name          text        not null check (char_length(name) between 1 and 60),
    -- 岗位：chair 主席、director 总监、lead 组长、login_tester 登录测试员、biz_tester 业务测试员、reviewer 评审员
    post          text        not null check (post in ('chair', 'director', 'lead', 'login_tester', 'biz_tester', 'reviewer')),
    duty          text        not null default '' check (char_length(duty) <= 2000),
    superior_id   uuid        references group_members(id) on delete set null,
    -- AI 成员的模型绑定：二选一，都空 = 还没绑（调度时不发言）。
    -- 节点角色（建群人节点上 roles.json 里的角色 id）或服务端角色（OpenAI API）
    node_role_id    text,
    server_role_id  uuid      references server_roles(id),
    created_at    timestamptz not null default clock_timestamp(),
    check ((kind = 'human' and user_id is not null and node_role_id is null and server_role_id is null)
        or (kind = 'ai' and user_id is null and (node_role_id is null or server_role_id is null)))
);
create index group_members_group_idx on group_members (group_id);

create table group_messages (
    id            uuid        primary key default gen_random_uuid(),
    group_id      uuid        not null references groups(id) on delete cascade,
    author_kind   text        not null check (author_kind in ('human', 'ai', 'system')),
    author_id     uuid        references group_members(id) on delete set null,
    text          text        not null check (char_length(text) <= 30000),
    -- 被 @ 的成员；@主席 = 主席成员的 id
    mentions      uuid[]      not null default '{}',
    reply_to      uuid        references group_messages(id) on delete set null,
    -- 引用的证据：需求条目号 / 走查截图 / 步骤号。反驳必须带证据
    evidence      jsonb       not null default '[]',
    -- 没发言成功（没有角色、额度用完、超时…）时为真，text 是原因
    is_error      boolean     not null default false,
    created_at    timestamptz not null default clock_timestamp()
);
create index group_messages_group_idx on group_messages (group_id, created_at);

create table group_actions (
    id            uuid        primary key default gen_random_uuid(),
    group_id      uuid        not null references groups(id) on delete cascade,
    message_id    uuid        not null references group_messages(id) on delete cascade,
    member_id     uuid        references group_members(id) on delete set null,
    -- 前三种是老管理员的提议（人点确认才执行），后面是群里 AI 的白名单动作
    kind          text        not null check (kind in (
        'create_module', 'generate_cases', 'run_tests',
        'ask_chairman', 'rebut', 'rule', 'escalate', 'update_dossier',
        'request_walkthrough', 'assign', 'report', 'read_req', 'search_chat')),
    args          jsonb       not null default '{}',
    why           text        not null default '' check (char_length(why) <= 600),
    -- pending 待人确认/待执行；confirmed 已执行；dismissed 被忽略；failed 没做成；rejected 服务端核对不通过（格式错、无证据）
    status        text        not null default 'pending' check (status in ('pending', 'confirmed', 'dismissed', 'failed', 'rejected')),
    result        text        not null default '' check (char_length(result) <= 2000),
    -- 老提议确认后发起测试落在这个节点上（必须还是这个人的）
    node_id       uuid        references nodes(id),
    decided_by    uuid        references users(id),
    created_at    timestamptz not null default clock_timestamp(),
    decided_at    timestamptz
);
create index group_actions_message_idx on group_actions (message_id);
create index group_actions_group_idx on group_actions (group_id, status);

-- 档案：结构化、带版本的事实库；群聊是过程，档案是结论。每个群一份，改动生成新版本
create table dossier_versions (
    id            uuid        primary key default gen_random_uuid(),
    group_id      uuid        not null references groups(id) on delete cascade,
    version       integer     not null check (version >= 1),
    -- 前置依赖、所需账号类型、登录流程、开房流程、入口路径、未决问题、已定结论……
    content       jsonb       not null default '{}',
    -- 被反驳的字段路径 → 反驳消息 id
    disputed      jsonb       not null default '{}',
    author_id     uuid        references group_members(id) on delete set null,
    note          text        not null default '' check (char_length(note) <= 600),
    created_at    timestamptz not null default clock_timestamp(),
    unique (group_id, version)
);

-- 阶段纪要：每个阶段结束时组长写，进入输入包代替翻聊天
create table stage_summaries (
    id            uuid        primary key default gen_random_uuid(),
    group_id      uuid        not null references groups(id) on delete cascade,
    stage         text        not null,
    text          text        not null check (char_length(text) <= 8000),
    author_id     uuid        references group_members(id) on delete set null,
    created_at    timestamptz not null default clock_timestamp()
);
create index stage_summaries_group_idx on stage_summaries (group_id, created_at);

-- 个人工作笔记：小，每轮可覆盖
create table member_notes (
    member_id     uuid        primary key references group_members(id) on delete cascade,
    text          text        not null default '' check (char_length(text) <= 4000),
    updated_at    timestamptz not null default clock_timestamp()
);

-- ========== 老模块对话迁进群表 ==========
-- 项目级群（总监群）和每个有对话的模块群；建群人 = 这个范围里最早发言的人。
-- 同一个范围里多个人的对话合并成一个群，按时间排。

insert into groups (project_id, module_id, creator_user_id)
select p.id, s.module_id, s.creator
from (
    select module_id, (array_agg(user_id order by created_at))[1] as creator
    from admin_messages group by module_id
) s
cross join lateral (
    select coalesce(
        (select project_id from modules where id = s.module_id),
        (select id from projects order by created_at limit 1)
    ) as id
) p
where p.id is not null;

-- 人类成员：每个在群里说过话的人一个，岗位都先记主席
insert into group_members (group_id, kind, user_id, name, post, duty)
select distinct g.id, 'human', m.user_id, u.name, 'chair', '主席'
from admin_messages m
join groups g on g.module_id is not distinct from m.module_id
join users u on u.id = m.user_id;

-- 老管理员：一个未绑模型的 AI 成员（岗位记总监；后续步骤按编制模板绑角色）
insert into group_members (group_id, kind, name, post, duty)
select g.id, 'ai', '管理员', 'director', '老模块对话里的管理员（迁移而来）'
from groups g
where exists (select 1 from admin_messages m where m.module_id is not distinct from g.module_id);

insert into group_messages (id, group_id, author_kind, author_id, text, is_error, created_at)
select m.id, g.id,
       case m.author when 'user' then 'human' else 'ai' end,
       case m.author
           when 'user' then (select id from group_members where group_id = g.id and user_id = m.user_id)
           else (select id from group_members where group_id = g.id and kind = 'ai' limit 1)
       end,
       m.text, m.is_error, m.created_at
from admin_messages m
join groups g on g.module_id is not distinct from m.module_id;

insert into group_actions (id, group_id, message_id, member_id, kind, args, why, status, result, node_id, decided_by, created_at, decided_at)
select p.id, gm.group_id, p.message_id,
       (select id from group_members where group_id = gm.group_id and kind = 'ai' limit 1),
       p.kind, p.args, p.why, p.status, p.result, p.node_id,
       case when p.status in ('confirmed', 'dismissed', 'failed') then p.user_id end,
       p.created_at, p.decided_at
from admin_proposals p
join group_messages gm on gm.id = p.message_id;
