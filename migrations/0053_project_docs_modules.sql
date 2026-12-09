-- 一个项目多份需求文档：每份归一个模块（同一模块再传一份就是新版本），有标题、AI 写的摘要和关键词。
alter table project_docs
    add column module_id      uuid        references modules(id) on delete set null,
    add column title          text        not null default '' check (char_length(title) <= 200),
    add column summary        text        not null default '' check (char_length(summary) <= 3000),
    add column keywords       text[]      not null default '{}',
    -- pending = 等着写摘要；running = 正在写；done / failed；skipped = 老数据，不写
    add column summary_status text        not null default 'skipped' check (summary_status in ('pending', 'running', 'done', 'failed', 'skipped')),
    add column summary_error  text        not null default '' check (char_length(summary_error) <= 600),
    add column uploaded_by    uuid        references users(id),
    -- 一次上传的一批；摘要都写完后按批往群里发一次「新需求」通知
    add column batch_id       uuid,
    add column notified_at    timestamptz;

-- 老文档按最近一次用它生成用例的模块归属
update project_docs d set module_id = (select r.module_id from casegen_requests r where r.doc_id = d.id order by r.requested_at desc, r.id limit 1);
-- 标题取第一个 Markdown 标题，没有就取第一行
update project_docs set title = left(coalesce(substring(content from '(?n)^#{1,6} +([^\n]+)'), split_part(content, E'\n', 1)), 100);

create index project_docs_module_idx on project_docs (module_id, created_at desc);
create index project_docs_summary_idx on project_docs (summary_status) where summary_status in ('pending', 'running');

-- 写摘要用哪个服务端角色（没选就不写），每份摘要的费用上限
alter table openai_settings
    add column summary_role_id   uuid   references server_roles(id) on delete set null,
    add column summary_cap_micro bigint not null default 1000000 check (summary_cap_micro > 0);
