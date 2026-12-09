-- 用例从什么状态开始。为空时按账号要求定：要求账号（account_identity）就由前置准备先登录好，不要求就不处理登录。
-- 登录类用例（测的就是登录本身）标 logged_out：前置准备只退出登录、停在登录页，账号交给用例自己输入。
-- 登录流程只有一份（自动化层的公共登录脚本），AI 执行和回归脚本都调用它，登录页改版只改一处。
alter table test_cases add column start_state text check (start_state in ('logged_in', 'logged_out'));
