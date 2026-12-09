-- 群聊改造第 3 步：需求按条目存（输入包只带编号和标题，正文按编号取）；组长结束阶段的动作。
create table requirement_items (
    id          uuid        primary key default gen_random_uuid(),
    project_id  uuid        not null references projects(id) on delete cascade,
    doc_id      uuid        not null references project_docs(id) on delete cascade,
    -- 在这版文档里的顺序
    seq         integer     not null check (seq >= 1),
    -- REQ-01 …；新版文档里标题没变的条目沿用旧编号
    code        text        not null,
    title       text        not null check (char_length(title) between 1 and 200),
    body        text        not null,
    unique (doc_id, code),
    unique (doc_id, seq)
);

alter table group_actions drop constraint group_actions_kind_check;
alter table group_actions add constraint group_actions_kind_check check (kind in (
    'create_module', 'generate_cases', 'run_tests',
    'ask_chairman', 'rebut', 'rule', 'escalate', 'update_dossier',
    'request_walkthrough', 'assign', 'report', 'read_req', 'search_chat', 'close_stage'));
