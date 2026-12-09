-- 一个账号可以同时有多个身份（如主播兼公会长、币商兼公会长）：用例要哪个身份，账号带有它就能领。
-- 原来的单个身份并进数组，空数组 = 不区分身份。
alter table test_accounts add column identities text[] not null default '{}';
update test_accounts set identities = array[identity] where identity is not null;
drop index test_accounts_identity;
alter table test_accounts drop column identity;
create index test_accounts_identities on test_accounts using gin (identities);
