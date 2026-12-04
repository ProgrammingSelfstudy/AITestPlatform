-- OpenAI 服务端角色和每月上限放进参数配置。Key 和接口地址只在服务器本机文件里，不进库，这里没有配置项。
insert into config_types (name, code, remark)
values ('OpenAI 服务端角色', 'openai', '服务端角色和每月上限。点编码进入；Key 只在服务器本机文件里');
