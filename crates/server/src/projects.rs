//! 新建项目（列表是 lib.rs 里已有的 `GET /api/projects`）。项目之间的模块、用例、需求文档、群、账号池都分开；页面右上角切换当前项目。
//! 新建项目只有管理员能做；项目不提供改名和删除（名字出现在各处接口地址里）。

use axum::Json;
use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::{HeaderMap, StatusCode};
use serde::Deserialize;

use crate::api::ApiState;
use crate::internal;

type ApiError = (StatusCode, String);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewProject {
    name: String,
}

/// 项目名：1–40 个字，不能有控制字符和 `/`（项目名会放进接口地址）。
pub(crate) fn check_name(raw: &str) -> Result<String, String> {
    let name = raw.trim();
    let count = name.chars().count();
    if count == 0 || count > 40 {
        return Err("项目名不能为空，且不超过 40 个字".into());
    }
    if name.chars().any(|c| c.is_control() || matches!(c, '/' | '\\' | '?' | '#')) {
        return Err("项目名里不能有控制字符和 / \\ ? #".into());
    }
    // 项目名要拼进请求地址：「.」「..」会被浏览器当成当前 / 上级目录改写掉，请求就发错地方了
    if name == "." || name == ".." {
        return Err("项目名不能是「.」或「..」".into());
    }
    Ok(name.to_string())
}

pub(crate) async fn api_create(State(state): State<ApiState>, headers: HeaderMap, body: Result<Json<NewProject>, JsonRejection>) -> Result<StatusCode, ApiError> {
    crate::configs::require_admin(&state, &headers).await?;
    let Json(body) = body.map_err(|_| (StatusCode::BAD_REQUEST, "参数格式无效".to_string()))?;
    let name = check_name(&body.name).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let inserted = sqlx::query("insert into projects (name) values ($1) on conflict (name) do nothing")
        .bind(&name)
        .execute(state.app.pool())
        .await
        .map_err(|e| internal("新建项目失败", e))?;
    if inserted.rows_affected() == 0 {
        return Err((StatusCode::CONFLICT, format!("项目「{name}」已经存在")));
    }
    Ok(StatusCode::CREATED)
}

#[cfg(test)]
mod tests {
    use super::check_name;

    #[test]
    fn 项目名_去掉首尾空白_拒绝空名_过长和斜杠() {
        assert_eq!(check_name("  需求29 ").unwrap(), "需求29");
        assert!(check_name("   ").is_err());
        assert!(check_name(&"字".repeat(41)).is_err());
        assert!(check_name("a/b").is_err());
        assert!(check_name("a\nb").is_err());
        assert!(check_name(".").is_err() && check_name("..").is_err(), "会被浏览器当成路径改写");
        assert!(check_name("a?b").is_err() && check_name("a#b").is_err());
        assert_eq!(check_name("v1.2").unwrap(), "v1.2", "名字里带点是可以的");
    }
}
