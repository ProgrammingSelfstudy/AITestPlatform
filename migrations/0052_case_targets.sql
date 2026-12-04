-- 用例区分四个端：安卓 App、iOS App、安卓网页、iOS 网页。每个端单独建执行、单独出结果。
alter table test_cases
    add column web_entry text check (web_entry in ('in_app', 'url')),
    add column web_url text;

-- 旧写法归一：h5 是 App 内网页，browser / web / pc 是浏览器链接
update test_cases set web_entry = case
        when exists (select 1 from unnest(platforms) p where lower(p) in ('h5', 'mweb', 'm-web')) then 'in_app'
        else 'url'
    end
 where exists (select 1 from unnest(platforms) p where lower(p) in ('h5', 'mweb', 'm-web', 'browser', 'web', 'pc'));

update test_cases c set platforms = coalesce(nullif(array(
    select t.code
      from unnest(array['android_app', 'ios_app', 'android_web', 'ios_web']) with ordinality as t(code, n)
     where exists (
        select 1 from unnest(c.platforms) p
         where case lower(p)
                 when 'android' then 'android_app' when 'app' then 'android_app' when 'ios' then 'ios_app'
                 when 'h5' then 'android_web' when 'mweb' then 'android_web' when 'm-web' then 'android_web'
                 when 'browser' then 'android_web' when 'web' then 'android_web' when 'pc' then 'android_web'
                 else lower(p)
               end = t.code)
     order by t.n), '{}'), array['android_app']);

alter table test_cases alter column platforms set default '{android_app}';

alter table runs add column target text not null default 'android_app'
    check (target in ('android_app', 'ios_app', 'android_web', 'ios_web'));
alter table tasks add column targets text[] not null default '{}';
alter table casegen_requests add column targets text[] not null default '{android_app}';

-- 项目的默认 web 测试链接；发任务时可以改，任务和执行各记一份当时用的
alter table projects add column web_url text;
alter table tasks add column web_url text, add column package_url text;
alter table runs add column web_url text;
