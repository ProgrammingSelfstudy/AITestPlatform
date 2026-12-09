-- 脚本自检、回归、自愈重跑时领的账号。
-- 网页脚本每次都从未登录开始，要靠脚本自己输入 {{account.xxx}} 登录；安卓 App 的 setup 也能用领到的账号登录，
-- 不再要求手机上事先登录好。账号按用例要求的用户类型（test_cases.account_identity）从账号池里挑，
-- 和 AI 执行、试跑共用同一个池：挑的时候账号必须空闲、没有被租约占着，挑中就标成 leased，用完放回。
create table script_account_holds (
    id                     uuid        primary key default gen_random_uuid(),
    script_id              uuid        not null references scripts(id),
    node_id                uuid        not null references nodes(id),
    serial                 text        not null,
    account_id             uuid        not null references test_accounts(id),
    -- self_check：自检；regression：回归；heal：自愈分诊前的重跑
    purpose                text        not null check (purpose in ('self_check', 'regression', 'heal')),
    created_at             timestamptz not null default clock_timestamp(),
    -- 凭证明文只给一次
    credentials_fetched_at timestamptz,
    released_at            timestamptz
);

-- 一个账号同时只能被一个占用拿着
create unique index script_account_holds_one_active on script_account_holds (account_id) where released_at is null;
create index script_account_holds_active_idx on script_account_holds (node_id, created_at) where released_at is null;
