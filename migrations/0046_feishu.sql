-- 群消息推送从钉钉换成飞书（用户决定）。地址和密钥照旧只在服务器本机文件里，不进库。
alter table group_messages rename column dingtalk_at to feishu_at;
alter table group_messages rename column dingtalk_attempts to feishu_attempts;
alter table group_messages rename column dingtalk_error to feishu_error;
alter index group_messages_dingtalk_idx rename to group_messages_feishu_idx;
-- 换渠道后旧的失败记录没有意义
update group_messages set feishu_attempts = 0, feishu_error = '' where feishu_at is null;
update config_types set name = '飞书推送', code = 'feishu',
  remark = '按岗位配飞书机器人，模块可单独配。点编码进入填写；地址和密钥只存在服务器本机文件里'
where code = 'dingtalk';
