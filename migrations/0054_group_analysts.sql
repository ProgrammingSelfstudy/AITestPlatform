-- 需求分析员：多个 AI 分头分析需求（前置条件、拆解细化、反向思维），互相提问，问题交总监或组长汇总后问主席。
-- 模块群和总监群都可以有；编制模板里编码写 analyst、analyst_2、analyst_3…
alter table group_members drop constraint group_members_post_check;
alter table group_members add constraint group_members_post_check
    check (post in ('chair', 'director', 'lead', 'login_tester', 'biz_tester', 'reviewer', 'analyst'));

update config_types set remark = '组建模块群、总监群时建哪些 AI 成员。编码是岗位：director、lead、login_tester、biz_tester、reviewer、analyst（同岗位第二个加 _2）；名称是成员名；值是职责。analyst（需求分析员）两种群都建，director 只在总监群，其余只在模块群'
where code = 'group_roster';

insert into config_items (type_id, name, code, value, sort)
select t.id, v.name, v.code, v.value, v.sort
from config_types t,
     (values ('前置条件分析员', 'analyst',
              '逐条读需求，找出每个功能要先满足什么：用户身份（比如主播身份从哪里来、怎么获得）、在哪个页面或房间里才有这个功能、要什么数据和状态（余额、等级、活动时间）。每个前置条件都去平台里找依据：read_case 的 query 搜现成用例，看账号池有没有这类用户，看档案里的流程。找不到依据的就是缺的，明确提出来。', 7),
             ('需求拆解员', 'analyst_2',
              '把需求拆成能单独测的最小功能点和规则，每点写清输入、操作、预期。凡是没写数值、没写边界、说法含糊（「适当」「较多」「及时」）、没写失败时怎么样的，都提成问题，带需求编号。', 8),
             ('反向思维员', 'analyst_3',
              '反着想：前置条件不满足会怎样，操作失败、权限不够、余额不足、重复点击、并发、断网重连、杀进程、时间和时区边界、多端（安卓、iOS、Web）表现不一致、和别的模块冲突。每一条需求里没写的异常情况都提成问题，带需求编号。', 9)
     ) as v(name, code, value, sort)
where t.code = 'group_roster';
