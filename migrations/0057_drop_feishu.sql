-- 去掉飞书推送和飞书应用（用户决定）：群消息上的推送状态列、参数配置里的「飞书推送」入口。
-- 本机的 feishu.json / feishu.app.json 不归数据库管，代码不再读它们。
drop index if exists group_messages_feishu_idx;
alter table group_messages
    drop column if exists feishu_at,
    drop column if exists feishu_attempts,
    drop column if exists feishu_error;
delete from config_items where type_id in (select id from config_types where code = 'feishu');
delete from config_types where code = 'feishu';
