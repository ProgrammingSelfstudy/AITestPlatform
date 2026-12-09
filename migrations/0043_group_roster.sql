-- 群聊改造第 7 步：群编制模板放进参数配置。组群时按它建成员（已经建好的群不跟着改，再组建一次只补缺的）。
-- 配置项编码 = 岗位（同一岗位要第二个人写成 biz_tester_2 这样），名称 = 成员名，值 = 职责。
insert into config_types (name, code, remark)
values ('群编制模板', 'group_roster', '组建模块群、总监群时建哪些 AI 成员。编码是岗位：director、lead、login_tester、biz_tester、reviewer（同岗位第二个加 _2）；名称是成员名；值是职责');
insert into config_items (type_id, name, code, value, sort)
select t.id, v.name, v.code, v.value, v.sort
from config_types t,
     (values ('组长', 'lead', '管进度，组织大家摸清本模块的前置条件、登录和开房流程，把结论写进档案，分工，裁决组内争议，向总监汇报', 1),
             ('登录测试员', 'login_tester', '负责登录和账号相关的前置条件', 2),
             ('业务测试员', 'biz_tester', '负责本模块的业务流程和需求', 3),
             ('评审员', 'reviewer', '专门挑刺：对没有依据的结论和用例提出带证据的反驳', 4),
             ('测试总监', 'director', '汇总各模块群的进展和风险，裁决组长交上来的争议，向主席汇报；裁不了的交给主席', 5)
     ) as v(name, code, value, sort)
where t.code = 'group_roster';
