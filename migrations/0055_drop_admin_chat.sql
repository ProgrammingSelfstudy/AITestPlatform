-- 删掉旧版「管理员对话」（2026-12-08，用户决定）：对话只用群聊。
-- 老对话在 0038 已原样复制进群表；这两张表此后不再读写。
drop table if exists admin_proposals;
drop table if exists admin_messages;
