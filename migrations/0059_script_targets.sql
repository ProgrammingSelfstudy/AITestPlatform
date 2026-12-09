-- 脚本按端区分：同一条用例在安卓 App、iOS 网页等不同端上的界面和元素标签不一样，脚本要分开存、分开获准、分开回归。
-- 端取自生成它的那次执行（runs.target），归档时由服务端填，不由节点上报。已有的脚本都来自安卓 App。
alter table scripts add column target text not null default 'android_app'
    check (target in ('android_app', 'ios_app', 'android_web', 'ios_web'));
update scripts s set target = r.target from runs r where r.id = s.source_run_id and s.target <> r.target;

-- 同一用例同样的内容只归档一次 → 按（用例，端）
alter table scripts drop constraint scripts_case_id_content_sha256_key;
alter table scripts add constraint scripts_case_target_content_key unique (case_id, target, content_sha256);

-- 同一用例同时只能有一个获准版本 → 每个端各一个
drop index scripts_one_approved_per_case;
create unique index scripts_one_approved_per_case_target on scripts (case_id, target) where status = 'approved';
