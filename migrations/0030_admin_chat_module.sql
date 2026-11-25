-- 管理员对话按模块分开：module_id 为空 = 项目级对话（模块列表页的「新建模块」对话，原来的老对话都归在这里）；
-- 有值 = 这个模块自己的对话，管理员只围绕它回答。模块删除时它的对话一起删。
alter table admin_messages add column module_id uuid references modules(id) on delete cascade;
create index admin_messages_scope_idx on admin_messages (user_id, module_id, created_at);
