use crate::common::constant::{EMPTY_ARC_STR, SEQ_JOB_ID};
use crate::common::datetime_utils::{now_millis, now_second_u32};
use crate::common::model::{ApiResult, PageResult};
use crate::common::share_data::ShareData;
use crate::console::model::job::JobQueryListRequest;
use crate::console::v1::{ERROR_CODE_NO_PERMISSION, ERROR_CODE_SYSTEM_ERROR};
use crate::job::model::actor_model::{
    JobManagerRaftReq, JobManagerRaftResult, JobManagerReq, JobManagerResult,
};
use crate::job::model::job::{JobKey, JobParam};
use crate::openapi::v1::model::job_model::{
    JobKeyQueryRequest, JobTaskHistoryRequest, JobTaskListRequest, TriggerJobRequest,
};
use crate::openapi::xxljob::model::XxlApiResult;
use crate::raft::store::{ClientRequest, ClientResponse};
use crate::schedule::model::actor_model::{ScheduleManagerReq, ScheduleManagerResult};
use crate::sequence::{SequenceRequest, SequenceResult};
use crate::task::model::actor_model::{TaskManagerReq, TriggerItem};
use actix_web::http::header;
use actix_web::web::Data;
use actix_web::{web, HttpRequest, HttpResponse, Responder};
use std::sync::Arc;
use subtle::ConstantTimeEq;

async fn do_create_job(
    share_data: Data<Arc<ShareData>>,
    mut param: JobParam,
) -> anyhow::Result<HttpResponse> {
    if let SequenceResult::NextId(id) = share_data
        .sequence_manager
        .send(SequenceRequest::GetNextId(SEQ_JOB_ID.clone()))
        .await??
    {
        param.id = Some(id);

        if param.key.is_none() || param.key.as_ref().unwrap().is_empty() {
            param.key = Some(Arc::new(uuid::Uuid::new_v4().to_string().replace('-', "")));
        }

        if let Some(ref key) = param.key {
            if !key.is_empty() {
                let namespace = param
                    .namespace
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("namespace is required when key is set"))?;
                let app_name = param
                    .app_name
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("app_name is required when key is set"))?;

                let job_key = JobKey::new(namespace, app_name, key);

                if let Ok(Ok(JobManagerResult::JobId(Some(_)))) = share_data
                    .job_manager
                    .send(JobManagerReq::GetJobIdByKey(job_key))
                    .await
                {
                    return Err(anyhow::anyhow!(
                        "job key already exists: namespace={}, app_name={}, key={}",
                        namespace,
                        app_name,
                        key
                    ));
                }
            }
        }

        param.update_time = Some(now_millis());
        if let ClientResponse::JobResp {
            resp: JobManagerRaftResult::JobInfo(job),
        } = share_data
            .raft_request_route
            .request(ClientRequest::JobReq {
                req: JobManagerRaftReq::AddJob(param),
            })
            .await?
        {
            Ok(HttpResponse::Ok().json(XxlApiResult::success(Some(job))))
        } else {
            Err(anyhow::anyhow!("create job result type error!"))
        }
    } else {
        Err(anyhow::anyhow!("get job id error!"))
    }
}
pub(crate) async fn create_job(
    share_data: Data<Arc<ShareData>>,
    web::Json(param): web::Json<JobParam>,
) -> impl Responder {
    match do_create_job(share_data, param).await {
        Ok(v) => v,
        Err(e) => {
            let error_msg = format!("create_job error,{}", e);
            log::error!("{}", &error_msg);
            HttpResponse::Ok().json(ApiResult::<()>::error(
                ERROR_CODE_SYSTEM_ERROR.to_string(),
                Some(error_msg),
            ))
        }
    }
}

async fn do_update_job(
    share_data: Data<Arc<ShareData>>,
    mut param: JobParam,
) -> anyhow::Result<HttpResponse> {
    let id = param.id.unwrap_or_default();
    if id == 0 {
        return Err(anyhow::anyhow!("job id is null"));
    }

    let original_job_info = if param.namespace.is_none() || param.app_name.is_none() {
        match share_data.job_manager.send(JobManagerReq::GetJob(id)).await {
            Ok(Ok(JobManagerResult::JobInfo(Some(info)))) => Some(info),
            _ => return Err(anyhow::anyhow!("job not found, id={}", id)),
        }
    } else {
        None
    };

    if let Some(ref key) = param.key {
        if !key.is_empty() {
            let (namespace, app_name) = match (&param.namespace, &param.app_name) {
                (Some(ns), Some(app)) => (ns.clone(), app.clone()),
                _ => {
                    let info = original_job_info
                        .as_ref()
                        .ok_or_else(|| anyhow::anyhow!("namespace/app_name is required"))?;
                    (info.namespace.clone(), info.app_name.clone())
                }
            };

            let job_key = JobKey::new(&namespace, &app_name, key);

            if let Ok(Ok(JobManagerResult::JobId(Some(existing_id)))) = share_data
                .job_manager
                .send(JobManagerReq::GetJobIdByKey(job_key))
                .await
            {
                if existing_id != id {
                    return Err(anyhow::anyhow!(
                        "job key already exists: namespace={}, app_name={}, key={}, existing_id={}",
                        namespace,
                        app_name,
                        key,
                        existing_id
                    ));
                }
            }
        }
    }

    param.update_time = Some(now_millis());
    share_data
        .raft_request_route
        .request(ClientRequest::JobReq {
            req: JobManagerRaftReq::UpdateJob(param),
        })
        .await?;
    Ok(HttpResponse::Ok().json(XxlApiResult::success(Some(()))))
}
pub(crate) async fn update_job(
    share_data: Data<Arc<ShareData>>,
    web::Json(param): web::Json<JobParam>,
) -> impl Responder {
    match do_update_job(share_data, param).await {
        Ok(v) => v,
        Err(e) => {
            let error_msg = format!("update_job error,{}", e);
            log::error!("{}", &error_msg);
            HttpResponse::Ok().json(ApiResult::<()>::error(
                ERROR_CODE_SYSTEM_ERROR.to_string(),
                Some(error_msg),
            ))
        }
    }
}

async fn do_remove_job(
    share_data: Data<Arc<ShareData>>,
    param: JobParam,
) -> anyhow::Result<HttpResponse> {
    let id = if let Some(id) = param.id {
        id
    } else {
        return Err(anyhow::anyhow!("job id is null"));
    };
    share_data
        .raft_request_route
        .request(ClientRequest::JobReq {
            req: JobManagerRaftReq::Remove(id),
        })
        .await?;
    Ok(HttpResponse::Ok().json(XxlApiResult::success(Some(()))))
}

pub(crate) async fn remove_job(
    share_data: Data<Arc<ShareData>>,
    web::Json(param): web::Json<JobParam>,
) -> impl Responder {
    match do_remove_job(share_data, param).await {
        Ok(v) => v,
        Err(e) => {
            let error_msg = format!("remove_job error,{}", e);
            log::error!("{}", &error_msg);
            HttpResponse::Ok().json(ApiResult::<()>::error(
                ERROR_CODE_SYSTEM_ERROR.to_string(),
                Some(error_msg),
            ))
        }
    }
}

pub(crate) async fn trigger_job(
    request: HttpRequest,
    share_data: Data<Arc<ShareData>>,
    web::Json(param): web::Json<TriggerJobRequest>,
) -> HttpResponse {
    let authorized = share_data
        .app_config
        .openapi_trigger_token
        .as_ref()
        .is_some_and(|expected| {
            request
                .headers()
                .get(header::AUTHORIZATION)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.split_once(' '))
                .is_some_and(|(scheme, token)| {
                    scheme.eq_ignore_ascii_case("Bearer")
                        && bool::from(token.as_bytes().ct_eq(expected.as_bytes()))
                })
        });
    if !authorized {
        return HttpResponse::Unauthorized()
            .insert_header((header::WWW_AUTHENTICATE, "Bearer"))
            .json(ApiResult::<()>::error(
                ERROR_CODE_NO_PERMISSION.to_string(),
                Some("invalid trigger credentials".to_string()),
            ));
    }
    if param.id == 0 {
        return HttpResponse::BadRequest().json(ApiResult::<()>::error(
            "INVALID_JOB_ID".to_string(),
            Some("job id must be positive".to_string()),
        ));
    }

    let unavailable = || {
        HttpResponse::ServiceUnavailable().json(ApiResult::<()>::error(
            ERROR_CODE_SYSTEM_ERROR.to_string(),
            Some("manual dispatch is unavailable".to_string()),
        ))
    };
    let job = match share_data
        .job_manager
        .send(JobManagerReq::GetJob(param.id))
        .await
    {
        Ok(Ok(JobManagerResult::JobInfo(Some(job)))) => job,
        Ok(Ok(JobManagerResult::JobInfo(None))) => {
            return HttpResponse::NotFound().json(ApiResult::<()>::error(
                "JOB_NOT_FOUND".to_string(),
                Some("job not found".to_string()),
            ));
        }
        _ => return unavailable(),
    };

    let item = TriggerItem::new_with_user(
        now_second_u32(),
        job,
        EMPTY_ARC_STR.clone(),
        Arc::new("openapi".to_string()),
        param.trigger_param,
    );
    match share_data
        .task_manager
        .send(TaskManagerReq::TriggerTaskList(vec![item]))
        .await
    {
        Ok(Ok(_)) => HttpResponse::Accepted().json(ApiResult::success(Some(()))),
        _ => unavailable(),
    }
}

pub(crate) async fn get_job_info(
    share_data: Data<Arc<ShareData>>,
    web::Query(param): web::Query<JobParam>,
) -> impl Responder {
    let id = param.id.unwrap_or_default();
    if let Ok(Ok(JobManagerResult::JobInfo(Some(job_info)))) =
        share_data.job_manager.send(JobManagerReq::GetJob(id)).await
    {
        HttpResponse::Ok().json(ApiResult::success(Some(job_info)))
    } else {
        let error_msg = format!("get_job_info error,id:{}", id);
        log::error!("{}", &error_msg);
        HttpResponse::Ok().json(ApiResult::<()>::error(
            ERROR_CODE_SYSTEM_ERROR.to_string(),
            Some(error_msg),
        ))
    }
}

pub(crate) async fn query_job_list(
    share_data: Data<Arc<ShareData>>,
    web::Query(request): web::Query<JobQueryListRequest>,
) -> impl Responder {
    let param = request.to_param();
    if let Ok(Ok(JobManagerResult::JobPageInfo(total_count, list))) = share_data
        .job_manager
        .send(JobManagerReq::QueryJob(param))
        .await
    {
        HttpResponse::Ok().json(ApiResult::success(Some(PageResult { total_count, list })))
    } else {
        HttpResponse::Ok().json(ApiResult::<()>::error(
            ERROR_CODE_SYSTEM_ERROR.to_string(),
            Some("query_job_list error".to_string()),
        ))
    }
}

/// 导出任务列表（JSON 格式）
pub(crate) async fn export_jobs(
    share_data: Data<Arc<ShareData>>,
    web::Query(request): web::Query<JobQueryListRequest>,
) -> impl Responder {
    let mut param = request.to_param();
    param.offset = 0;
    param.limit = 0xffff_ffff;
    if let Ok(Ok(JobManagerResult::JobPageInfo(_total_count, list))) = share_data
        .job_manager
        .send(JobManagerReq::QueryJob(param))
        .await
    {
        HttpResponse::Ok()
            .insert_header(("Content-Disposition", "attachment; filename=\"jobs.json\""))
            .json(ApiResult::success(Some(list)))
    } else {
        HttpResponse::Ok().json(ApiResult::<()>::error(
            ERROR_CODE_SYSTEM_ERROR.to_string(),
            Some("export_jobs error".to_string()),
        ))
    }
}

/// 导入任务列表（JSON 格式）
pub(crate) async fn import_jobs(
    share_data: Data<Arc<ShareData>>,
    web::Json(params): web::Json<Vec<JobParam>>,
) -> impl Responder {
    let mut success_count = 0u64;
    let mut fail_count = 0u64;
    let mut errors: Vec<String> = Vec::new();

    for mut param in params {
        param.migrate_legacy_glue_source();
        // 为每个导入的任务分配新 id
        match share_data
            .sequence_manager
            .send(SequenceRequest::GetNextId(SEQ_JOB_ID.clone()))
            .await
        {
            Ok(Ok(SequenceResult::NextId(id))) => {
                param.id = Some(id);
                param.update_time = Some(now_millis());
                match share_data
                    .raft_request_route
                    .request(ClientRequest::JobReq {
                        req: JobManagerRaftReq::AddJob(param),
                    })
                    .await
                {
                    Ok(_) => success_count += 1,
                    Err(e) => {
                        fail_count += 1;
                        errors.push(format!("add job error: {}", e));
                    }
                }
            }
            _ => {
                fail_count += 1;
                errors.push("get job id error".to_string());
            }
        }
    }

    let msg = format!(
        "import done: {} success, {} failed",
        success_count, fail_count
    );
    if fail_count > 0 {
        HttpResponse::Ok().json(ApiResult::<String>::error(
            ERROR_CODE_SYSTEM_ERROR.to_string(),
            Some(format!("{}, errors: {:?}", msg, errors)),
        ))
    } else {
        HttpResponse::Ok().json(ApiResult::success(Some(msg)))
    }
}

pub(crate) async fn query_job_task_list(
    share_data: Data<Arc<ShareData>>,
    web::Query(request): web::Query<JobTaskListRequest>,
) -> impl Responder {
    let param = request.to_param();
    if let Ok(Ok(JobManagerResult::JobTaskLogPageInfo(total_count, list))) = share_data
        .job_manager
        .send(JobManagerReq::QueryJobTaskLog(param))
        .await
    {
        HttpResponse::Ok().json(ApiResult::success(Some(PageResult { total_count, list })))
    } else {
        HttpResponse::Ok().json(ApiResult::<()>::error(
            ERROR_CODE_SYSTEM_ERROR.to_string(),
            Some("query_job_task_list error".to_string()),
        ))
    }
}

pub(crate) async fn query_latest_task_history(
    share_data: Data<Arc<ShareData>>,
    web::Query(request): web::Query<JobTaskHistoryRequest>,
) -> impl Responder {
    let param = request.to_param();
    if let Ok(Ok(ScheduleManagerResult::JobTaskLogPageInfo(total_count, list))) = share_data
        .schedule_manager
        .send(ScheduleManagerReq::QueryJobTaskLog(param))
        .await
    {
        HttpResponse::Ok().json(ApiResult::success(Some(PageResult { total_count, list })))
    } else {
        HttpResponse::Ok().json(ApiResult::<()>::error(
            ERROR_CODE_SYSTEM_ERROR.to_string(),
            Some("query_latest_task_history error".to_string()),
        ))
    }
}

pub(crate) async fn get_job_id_by_key(
    share_data: Data<Arc<ShareData>>,
    web::Query(request): web::Query<JobKeyQueryRequest>,
) -> impl Responder {
    match request.to_job_key() {
        Some(job_key) => {
            if let Ok(Ok(JobManagerResult::JobId(job_id))) = share_data
                .job_manager
                .send(JobManagerReq::GetJobIdByKey(job_key))
                .await
            {
                HttpResponse::Ok().json(ApiResult::success(job_id))
            } else {
                let error_msg = "get_job_id_by_key error";
                log::error!("{}", error_msg);
                HttpResponse::Ok().json(ApiResult::<u64>::error(
                    ERROR_CODE_SYSTEM_ERROR.to_string(),
                    Some(error_msg.to_string()),
                ))
            }
        }
        None => HttpResponse::Ok().json(ApiResult::<u64>::error(
            ERROR_CODE_SYSTEM_ERROR.to_string(),
            Some("invalid job key parameters".to_string()),
        )),
    }
}

pub(crate) async fn get_job_info_by_key(
    share_data: Data<Arc<ShareData>>,
    web::Query(request): web::Query<JobKeyQueryRequest>,
) -> impl Responder {
    match request.to_job_key() {
        Some(job_key) => {
            if let Ok(Ok(JobManagerResult::JobId(Some(job_id)))) = share_data
                .job_manager
                .send(JobManagerReq::GetJobIdByKey(job_key))
                .await
            {
                if let Ok(Ok(JobManagerResult::JobInfo(job_info))) = share_data
                    .job_manager
                    .send(JobManagerReq::GetJob(job_id))
                    .await
                {
                    HttpResponse::Ok().json(ApiResult::success(job_info))
                } else {
                    let error_msg = format!("get_job_info error, job_id:{}", job_id);
                    log::error!("{}", &error_msg);
                    HttpResponse::Ok().json(ApiResult::<()>::error(
                        ERROR_CODE_SYSTEM_ERROR.to_string(),
                        Some(error_msg),
                    ))
                }
            } else {
                HttpResponse::Ok().json(ApiResult::<()>::success(None))
            }
        }
        None => HttpResponse::Ok().json(ApiResult::<()>::error(
            ERROR_CODE_SYSTEM_ERROR.to_string(),
            Some("invalid job key parameters".to_string()),
        )),
    }
}
