-- 群聊改造第 8 步（钉钉，只推送）：记哪些群消息已经发到钉钉。
alter table group_messages add column dingtalk_at timestamptz;
alter table group_messages add column dingtalk_attempts integer not null default 0 check (dingtalk_attempts >= 0);
alter table group_messages add column dingtalk_error text not null default '' check (char_length(dingtalk_error) <= 600);
create index group_messages_dingtalk_idx on group_messages (created_at) where dingtalk_at is null;
