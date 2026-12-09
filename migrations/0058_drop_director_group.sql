-- 去掉总监群和测试总监岗位（用户决定）：组长的汇报和上交直接给主席，在网页的群和「待你决定」里处理；新建模块由人在网页上做。
-- 项目级的群（没有模块的就是总监群）连同成员、消息、动作一起删掉。
delete from groups where module_id is null;
drop index if exists groups_project_idx;
alter table groups alter column module_id set not null;

-- 模块群里交给总监、还没结论的上交，改成交给主席；中转用的参数去掉
update group_actions set args = (args - 'relay' - 'relay_group') || '{"to":"chair"}'
 where kind = 'escalate' and args->>'to' = 'director';

delete from group_members where post = 'director';
alter table group_members drop constraint group_members_post_check;
alter table group_members add constraint group_members_post_check
    check (post in ('chair', 'lead', 'login_tester', 'biz_tester', 'reviewer', 'analyst'));

-- AI 不再能提议新建模块
delete from group_actions where kind = 'create_module';
alter table group_actions drop constraint group_actions_kind_check;
alter table group_actions add constraint group_actions_kind_check check (kind in (
    'generate_cases', 'run_tests',
    'ask_chairman', 'rebut', 'rule', 'escalate', 'update_dossier',
    'request_walkthrough', 'assign', 'report', 'read_req', 'search_chat', 'close_stage',
    'finish_task', 'read_case'));

-- 群编制模板：去掉总监
delete from config_items i using config_types t
 where t.id = i.type_id and t.code = 'group_roster' and (i.code = 'director' or i.code like 'director\_%');
update config_types set remark = '组建模块群时建哪些 AI 成员。编码是岗位：lead、login_tester、biz_tester、reviewer、analyst（同岗位第二个加 _2）；名称是成员名；值是职责'
 where code = 'group_roster';
