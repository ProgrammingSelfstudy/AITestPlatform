-- 页面发起回归时可以指定设备：为空表示任意一台能跑这一端（安卓 / iOS）的空闲设备都可以领。
-- 实际用的设备仍记在 serial（领取时写入）。
alter table regression_requests add column wanted_serial text check (wanted_serial is null or char_length(wanted_serial) between 1 and 128);
