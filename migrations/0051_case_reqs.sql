-- 生成的用例记下它依据的需求条目编号（REQ-xx），方便追溯
alter table test_cases add column req_codes text[] not null default '{}';
