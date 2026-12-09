-- 公共流程：项目里标成「登录」「退出登录」的用例，它的已获准脚本给其他用例的前置准备调用
-- （要账号的用例先跑登录脚本；页面已登录时先跑退出脚本）。登录页改版只修这一个脚本，自愈也修它。
-- 每个项目每种最多一条（归档的不算）。
alter table test_cases add column shared_flow text check (shared_flow in ('login', 'logout'));
create unique index test_cases_shared_flow_unique on test_cases (project_id, shared_flow) where shared_flow is not null and status <> 'archived';
