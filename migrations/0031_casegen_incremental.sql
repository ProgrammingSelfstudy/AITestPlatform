-- 用例逐条生成：先出大纲，再一条一条生成、一条一条入库。
-- 中途失败（超时、额度用完…）时，已经生成的保留，「继续生成」只生成还没生成的，不重新生成已有的。
alter table casegen_requests drop constraint casegen_requests_status_check;
alter table casegen_requests add constraint casegen_requests_status_check
    check (status in ('queued', 'running', 'finished', 'failed', 'cancelled', 'partial'));
-- 大纲：[{no, title, scope, shots, status: pending|done|failed, code, reason}]；空 = 还没出大纲
alter table casegen_requests add column outline jsonb;
-- 节点最近一次回报进度的时间：每出一条用例就刷新，卡住判断以它为准，不再按整次领取时间算
alter table casegen_requests add column progress_at timestamptz;

-- 用例生成每一步（出大纲、生成一条用例）的时限，每一步重新计时
insert into config_types (name, code, remark)
values ('用例生成', 'casegen', '用例生成的时限：出大纲、生成每一条用例各自计时，一条生成结束后下一条重新计时');
insert into config_items (type_id, name, code, value, label, group_name, sort, remark)
select t.id, '单步时限', 'total_timeout_s', '1800', '秒', 'timeout', 1, '出大纲、生成每一条用例各自的总时限；60 到 7200 秒'
from config_types t where t.code = 'casegen';
