-- 账号类型（自然用户 / 投流用户）：和身份（语聊主播、普通用户…）是两回事，一个账号各选一个。
-- 选项在「参数配置 → 账号类型」里维护，这里只存编码；空 = 没标类型。
alter table test_accounts add column source text;

insert into config_types (name, code, remark)
values ('账号类型', 'account_source', '账号是自然用户还是投流用户（编码即类型标识，不要放账号密码）');
insert into config_items (type_id, name, code, value, label, group_name, sort, remark)
select t.id, v.name, v.code, v.code, '', '', v.sort, v.remark
from config_types t,
     (values ('自然用户', 'natural', 1, '自然流量来的用户'), ('投流用户', 'ad', 2, '投放广告买量来的用户')) as v(name, code, sort, remark)
where t.code = 'account_source';

-- 「普通用户」是身份，不等于投流用户：改掉误导的编码和分组（没有这个身份的环境不受影响）
update config_items set code = 'normal_user', group_name = '通用', remark = '通用身份，自然用户和投流用户都可能是'
 where code = 'ad_normal_user' and type_id = (select id from config_types where code = 'account_identity');
update test_accounts set identities = array_replace(identities, 'ad_normal_user', 'normal_user') where 'ad_normal_user' = any(identities);
update test_cases set account_identity = 'normal_user' where account_identity = 'ad_normal_user';
update runs set account_identity = 'normal_user' where account_identity = 'ad_normal_user';
