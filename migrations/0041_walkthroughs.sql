-- 群聊改造第 4 步：手机走查。走查也是一个 run（派发、设备锁、账号租约、脱敏、步骤和截图上传、断线恢复都复用），
-- 但没有用例、不经过 Judge。
alter table runs add column kind text not null default 'case' check (kind in ('case', 'walkthrough'));
alter table runs alter column case_id drop not null;
alter table runs add constraint runs_case_matches_kind check ((kind = 'walkthrough') = (case_id is null));

create table walkthroughs (
    run_id        uuid        primary key references runs(id) on delete cascade,
    group_id      uuid        not null references groups(id) on delete cascade,
    requested_by  uuid        references group_members(id) on delete set null,
    action_id     uuid        references group_actions(id) on delete set null,
    goal          text        not null check (char_length(goal) <= 1000),
    -- 为真时平台不先登录，由走查执行员自己用占位符登录（要摸清登录流程时用）
    self_login    boolean     not null default false,
    -- 流程记录发回群里的时刻；空 = 还没发
    reported_at   timestamptz,
    created_at    timestamptz not null default clock_timestamp()
);
create index walkthroughs_group_idx on walkthroughs (group_id);
