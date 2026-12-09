-- AI 发言记下「拼输入包时看到了哪一刻」。成员思考期间别人发来的 @ 不能被它随后的回复当成已回应。
alter table group_messages add column seen_until timestamptz;
