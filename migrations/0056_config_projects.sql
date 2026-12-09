-- 参数配置里加内置入口「项目」：看全部项目、新建项目、配置各项目的 web 测试链接。项目本身在 projects 表，这里没有配置项。
insert into config_types (name, code, remark)
values ('项目', 'projects', '项目列表：新建项目、配置 web 测试链接。点编码进入')
on conflict do nothing;
