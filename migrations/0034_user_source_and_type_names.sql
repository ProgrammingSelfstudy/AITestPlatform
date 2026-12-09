-- 名称统一：用户来源（自然用户 / 投流用户）和用户类型（普通用户、语聊用户、语聊主播、语聊公会长、币商）。
-- 编码和字段不变（account_source / account_identity），只改页面上看到的名称。
update config_types set name = '用户来源', remark = '账号是自然用户还是投流用户，一个账号选一个（编码即标识，不要放账号密码）' where code = 'account_source';
update config_types set name = '用户类型', remark = '账号的用户类型（普通用户、语聊用户、语聊主播、语聊公会长、币商…），一个账号可以同时有多个；用例按用户类型选号（编码即标识，不要放账号密码）' where code = 'account_identity';
-- 「自然用户」现在是用户来源，不再当用户类型的分组；币商不带「语聊」二字
update config_items set group_name = ''
 where group_name in ('自然用户', '通用') and type_id = (select id from config_types where code = 'account_identity');
update config_items set name = '币商'
 where code = 'voice_coin_dealer' and name = '语聊币商' and type_id = (select id from config_types where code = 'account_identity');
