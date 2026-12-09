-- 任务记发起人（OpenAI 按发起人记账；命令行建的任务没有发起人）
alter table tasks add column created_by uuid references users(id);
-- 授权带推理强度（用节点角色里选的档位，价格和输出上限仍按服务端角色）和所在的群（受群上限约束）
alter table openai_grants add column effort text check (char_length(effort) between 1 and 20);
alter table openai_grants add column group_id uuid;
