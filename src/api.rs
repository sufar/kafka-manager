/// 统一 API 分发器
/// 前端通过 Tauri command 调用，method 为字符串（如 "cluster.list"），参数为 JSON Value

use crate::config::KafkaConfig;
use crate::db::cluster::{ClusterStore, CreateClusterRequest, UpdateClusterRequest};
use crate::db::cluster_group::{ClusterGroupStore, CreateClusterGroupRequest, UpdateClusterGroupRequest};
use crate::db::favorite::{
    create_favorite, create_group, delete_favorite, delete_favorite_by_topic,
    delete_group, get_all_favorites_with_groups, get_all_groups_with_count, get_favorite_by_id,
    get_group_by_id, is_topic_favorite, update_favorite, update_group,
    CreateFavoriteRequest, CreateGroupRequest, UpdateFavoriteRequest, UpdateGroupRequest,
};
use crate::db::topic_history::{
    clear_history, delete_history, delete_history_by_topic, get_history_list,
    record_history,
};
use crate::db::sent_message::{
    clear_sent_message_history, delete_sent_message, delete_sent_messages_by_topic, get_sent_message_list, record_sent_message,
};
use crate::db::settings::SettingStore;
use crate::api_import_export::ImportDataRequest;
use crate::db::topic::TopicStore;
use crate::db::topic_template::{
    CreateTopicTemplateRequest, TopicTemplateStore,
    UpdateTopicTemplateRequest,
};
use crate::error::{AppError, Result};
use crate::kafka::offset::KafkaOffsetManager;
use crate::kafka::throughput::KafkaThroughputCalculator;
use crate::db::schema_registry::{SchemaRegistryStore, SchemaStore};
use base64::Engine;
use crate::kafka::avro::AvroCodec;
use crate::kafka::protobuf::ProtobufCodec;
use crate::telemetry;
use crate::AppState;
use crate::RefreshState;
use serde_json::Value;
use std::collections::{BinaryHeap, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

/// 消息扫描属于重 I/O 操作。全局限制并发，避免多个“扫描全部保留消息”任务同时打满 Broker。
static MESSAGE_QUERY_SEMAPHORE: Semaphore = Semaphore::const_new(2);

/// 流式消息事件（通过 Tauri Channel 发送给前端，data 为结构化 JSON 对象，
/// 前端直接使用，无需 JSON.parse——避免消息体被双重序列化）
#[derive(Clone, Debug, serde::Serialize)]
pub struct StreamEvent {
    pub event: String,
    pub data: Value,
}

impl StreamEvent {
    fn new(event: &str, data: Value) -> Self {
        Self { event: event.to_string(), data }
    }
}

/// RefreshGuard - RAII guard to automatically clear refresh state when refresh completes
struct RefreshGuard {
    cluster_id: String,
    refresh_state: Arc<Mutex<RefreshState>>,
}

impl Drop for RefreshGuard {
    fn drop(&mut self) {
        let mut state = self.refresh_state.lock().expect("refresh state poisoned");
        state.refreshing_clusters.remove(&self.cluster_id);
    }
}

// Helper functions for parameter extraction
fn get_string_param(body: &Value, key: &str) -> Result<String> {
    body.get(key)
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| AppError::BadRequest(format!("Missing or invalid parameter: {}", key)))
        .and_then(|s| {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Err(AppError::BadRequest(format!("Parameter '{}' cannot be empty", key)))
            } else if trimmed.len() > 256 {
                Err(AppError::BadRequest(format!("Parameter '{}' exceeds maximum length of 256 characters", key)))
            } else {
                Ok(trimmed.to_string())
            }
        })
}

// Helper function for long text parameters (e.g., style_json, config JSON)
fn get_long_string_param(body: &Value, key: &str) -> Result<String> {
    body.get(key)
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| AppError::BadRequest(format!("Missing or invalid parameter: {}", key)))
        .and_then(|s| {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Err(AppError::BadRequest(format!("Parameter '{}' cannot be empty", key)))
            } else {
                Ok(trimmed.to_string())
            }
        })
}

/// 获取集群 ID 参数，带格式验证
fn get_cluster_id_param(body: &Value) -> Result<String> {
    let cluster_id = get_string_param(body, "cluster_id")?;
    // 集群 ID 只能包含字母、数字、连字符和下划线
    if !cluster_id.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_') {
        return Err(AppError::BadRequest("Cluster ID can only contain letters, numbers, hyphens, and underscores".to_string()));
    }
    Ok(cluster_id)
}

/// 获取 Topic 名称参数，带格式验证
fn get_topic_name_param(body: &Value) -> Result<String> {
    let topic_name = get_string_param(body, "topic_name")?;
    // Topic 名称验证：不能包含某些特殊字符
    if topic_name.contains(' ') || topic_name.contains('"') || topic_name.contains(',') {
        return Err(AppError::BadRequest("Topic name cannot contain spaces, quotes, or commas".to_string()));
    }
    Ok(topic_name)
}

/// 确保集群客户端已创建（如果未创建则自动创建）
/// 如果内存中不存在，则从数据库加载集群配置并建立连接
async fn ensure_cluster_client(
    state: &AppState,
    cluster_id: &str,
) -> Result<Arc<crate::config::KafkaConfig>> {
    use tokio::time::Duration;

    tracing::info!("ensure_cluster_client called for cluster: {}", cluster_id);

    // 首先尝试从内存中获取配置
    let clients = state.get_clients();
    if let Some(config) = clients.get_config(cluster_id) {
        tracing::info!("Found config in memory for cluster: {}", cluster_id);
        return Ok(config);
    }

    tracing::info!("Config not in memory, fetching from database for cluster: {}", cluster_id);

    // 从数据库获取集群配置（带重试）
    let mut cluster = None;
    let mut last_db_error = None;

    // 最多重试 3 次
    for attempt in 0..3 {
        tracing::info!("Attempting to fetch cluster '{}' from database (attempt {}/{})", cluster_id, attempt + 1, 3);

        match ClusterStore::get_by_name(state.db.inner(), cluster_id).await {
            Ok(Some(c)) => {
                tracing::info!("Successfully fetched cluster '{}' from database", cluster_id);
                cluster = Some(c);
                break;
            }
            Ok(None) => {
                tracing::warn!("Cluster '{}' not found in database (attempt {}), retrying...", cluster_id, attempt + 1);
                last_db_error = Some(AppError::NotConnected(format!("Cluster '{}' is not connected", cluster_id)));
                if attempt < 2 {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
            Err(e) => {
                tracing::warn!("Database error fetching cluster '{}': {} (attempt {}), retrying...", cluster_id, e, attempt + 1);
                last_db_error = Some(e);
                if attempt < 2 {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
    }

    let cluster = cluster.ok_or_else(|| last_db_error.unwrap_or_else(|| {
        AppError::NotConnected(format!("Cluster '{}' is not connected", cluster_id))
    }))?;

    let config = crate::config::KafkaConfig {
        brokers: cluster.brokers,
        request_timeout_ms: cluster.request_timeout_ms as u32,
        operation_timeout_ms: cluster.operation_timeout_ms as u32,
    };

    tracing::info!("Creating connection pool for cluster: {}", cluster_id);

    // 建立连接池连接
    state.pools.add_cluster(cluster_id, &config, &state.config.pool).await?;

    // 更新 Kafka 客户端
    let current_clients = state.get_clients();
    let new_clients = current_clients.with_added_cluster(cluster_id, &config)?;
    state.set_clients(new_clients.into());

    // 等待连接建立
    tokio::time::sleep(Duration::from_millis(200)).await;

    let updated_clients = state.get_clients();
    updated_clients.get_config(cluster_id)
        .ok_or_else(|| AppError::NotFound(format!("Failed to get config for cluster '{}'", cluster_id)))
}

/// 获取或创建 admin 客户端
/// 如果内存中不存在，则从数据库加载集群配置并建立连接
async fn get_or_create_admin_client(
    state: &AppState,
    cluster_id: &str,
) -> Result<Arc<crate::kafka::KafkaAdmin>> {
    use tokio::time::Duration;

    tracing::info!("get_or_create_admin_client called for cluster: {}", cluster_id);

    // 首先尝试从内存中获取
    let clients = state.get_clients();
    if let Some(admin) = clients.get_admin(cluster_id) {
        tracing::info!("Found admin client in memory for cluster: {}", cluster_id);
        return Ok(admin);
    }

    tracing::info!("Admin client not in memory, fetching from database for cluster: {}", cluster_id);

    // 从数据库获取集群配置（带重试）
    let mut cluster = None;
    let mut last_db_error = None;

    // 最多重试 3 次，因为数据库连接可能还没完全准备好
    for attempt in 0..3 {
        tracing::info!("Attempting to fetch cluster '{}' from database (attempt {}/{})", cluster_id, attempt + 1, 3);

        match ClusterStore::get_by_name(state.db.inner(), cluster_id).await {
            Ok(Some(c)) => {
                tracing::info!("Successfully fetched cluster '{}' from database", cluster_id);
                cluster = Some(c);
                break;
            }
            Ok(None) => {
                // 集群不存在，等待后重试
                tracing::warn!("Cluster '{}' not found in database (attempt {}), retrying...", cluster_id, attempt + 1);
                last_db_error = Some(AppError::NotConnected(format!("Cluster '{}' is not connected", cluster_id)));
                if attempt < 2 {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
            Err(e) => {
                tracing::warn!("Database error fetching cluster '{}': {} (attempt {}), retrying...", cluster_id, e, attempt + 1);
                last_db_error = Some(e);
                if attempt < 2 {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
    }

    let cluster = cluster.ok_or_else(|| last_db_error.unwrap_or_else(|| {
        AppError::NotConnected(format!("Cluster '{}' is not connected", cluster_id))
    }))?;

    let config = crate::config::KafkaConfig {
        brokers: cluster.brokers,
        request_timeout_ms: cluster.request_timeout_ms as u32,
        operation_timeout_ms: cluster.operation_timeout_ms as u32,
    };

    tracing::info!("Creating connection pool for cluster: {}", cluster_id);

    // 建立连接池连接
    state.pools.add_cluster(cluster_id, &config, &state.config.pool).await?;

    // 更新 Kafka 客户端（使用 with_added_cluster 创建新的客户端集合）
    let current_clients = state.get_clients();
    let new_clients = current_clients.with_added_cluster(cluster_id, &config)?;
    state.set_clients(new_clients.into());

    // 获取新的客户端
    let updated_clients = state.get_clients();

    // 如果获取 admin 失败，等待连接建立后重试
    match updated_clients.get_admin(cluster_id) {
        Some(admin) => {
            tracing::info!("Successfully created admin client for cluster: {}", cluster_id);
            Ok(admin)
        }
        None => {
            tracing::warn!("Admin client not found after creation, waiting and retrying for cluster: {}", cluster_id);
            // 等待连接完全建立
            tokio::time::sleep(Duration::from_millis(100)).await;
            let retry_clients = state.get_clients();
            retry_clients.get_admin(cluster_id)
                .ok_or_else(|| AppError::NotFound(format!("Failed to get admin client for cluster '{}'", cluster_id)))
        }
    }
}

/// 获取或创建 admin 客户端和配置
/// 如果内存中不存在，则从数据库加载集群配置并建立连接
#[allow(dead_code)]
async fn get_or_create_admin_client_and_config(
    state: &AppState,
    cluster_id: &str,
) -> Result<(Arc<crate::kafka::KafkaAdmin>, Arc<crate::config::KafkaConfig>)> {
    // 首先尝试从内存中获取
    let clients = state.get_clients();
    if let Some(admin) = clients.get_admin(cluster_id) {
        if let Some(config) = clients.get_config(cluster_id) {
            return Ok((admin, config));
        }
    }

    // 从数据库获取集群配置
    let cluster = ClusterStore::get_by_name(state.db.inner(), cluster_id)
        .await?
        .ok_or_else(|| AppError::NotConnected(format!("Cluster '{}' is not connected", cluster_id)))?;

    let config = crate::config::KafkaConfig {
        brokers: cluster.brokers,
        request_timeout_ms: cluster.request_timeout_ms as u32,
        operation_timeout_ms: cluster.operation_timeout_ms as u32,
    };
    let config = Arc::new(config);

    // 建立连接池连接
    state.pools.add_cluster(cluster_id, &config, &state.config.pool).await?;

    // 获取新的客户端
    let new_clients = state.get_clients();
    let admin = new_clients.get_admin(cluster_id)
        .ok_or_else(|| AppError::NotFound(format!("Failed to get admin client for cluster '{}'", cluster_id)))?;

    Ok((admin, config))
}

fn get_i64_param(body: &Value, key: &str) -> Result<i64> {
    body.get(key)
        .and_then(|v| v.as_i64())
        .ok_or_else(|| AppError::BadRequest(format!("Missing or invalid parameter: {}", key)))
}

fn get_i64_param_opt(body: &Value, key: &str) -> Option<i64> {
    body.get(key).and_then(|v| v.as_i64())
}

fn get_string_param_opt(body: &Value, key: &str) -> Option<String> {
    body.get(key)
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn get_i32_param(body: &Value, key: &str) -> Result<i32> {
    body.get(key)
        .and_then(|v| v.as_i64())
        .map(|v| v as i32)
        .ok_or_else(|| AppError::BadRequest(format!("Missing or invalid parameter: {}", key)))
}

fn get_optional_string_param(body: &Value, key: &str) -> Option<String> {
    body.get(key).and_then(|v| v.as_str()).map(|s| s.to_string())
}

fn get_optional_i64_param(body: &Value, key: &str) -> Option<i64> {
    body.get(key).and_then(|v| v.as_i64())
}

/// Get an optional i64 parameter that can be null (returns Some(None) for null, None for missing)
fn get_nullable_i64_param(body: &Value, key: &str) -> Option<Option<i64>> {
    match body.get(key) {
        Some(v) if v.is_null() => Some(None),
        Some(v) => v.as_i64().map(Some),
        None => None,
    }
}

fn get_optional_i32_param(body: &Value, key: &str) -> Option<i32> {
    body.get(key).and_then(|v| v.as_i64()).map(|v| v as i32)
}

#[allow(dead_code)]
fn get_bool_param(body: &Value, key: &str) -> Result<bool> {
    body.get(key)
        .and_then(|v| v.as_bool())
        .ok_or_else(|| AppError::BadRequest(format!("Missing or invalid parameter: {}", key)))
}

fn get_optional_bool_param(body: &Value, key: &str) -> Option<bool> {
    body.get(key).and_then(|v| v.as_bool())
}

fn get_hashmap_param(body: &Value, key: &str) -> HashMap<String, String> {
    body.get(key)
        .and_then(|v| v.as_object())
        .map(|obj| {
            obj.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

fn get_string_array_param(body: &Value, key: &str) -> Vec<String> {
    body.get(key)
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

// Main request handler
/// 启动流式消息查询，返回事件接收端（由 Tauri command 转发到前端 Channel）
///
/// 事件流：start -> batch* -> complete / error（desc 查询直接降序推送，无 order 事件）
/// 调用方负责：消费 receiver 并转发、超时/取消时调用 cancel_token.cancel()
pub async fn start_message_list_stream(
    state: AppState,
    body: Value,
    cancel_token: CancellationToken,
) -> Result<mpsc::Receiver<StreamEvent>> {
    let cluster_id = get_string_param(&body, "cluster_id")?;
    let topic = get_string_param(&body, "topic")?;
    let partition = get_optional_i32_param(&body, "partition");
    let offset = get_optional_i64_param(&body, "offset");
    let max_messages = get_optional_i64_param(&body, "max_messages").map(|v| v as usize);
    let limit = get_optional_i64_param(&body, "limit").map(|v| v as usize);
    let start_time = get_optional_i64_param(&body, "start_time");
    let end_time = get_optional_i64_param(&body, "end_time");
    let search = get_optional_string_param(&body, "search");
    let search_in = get_optional_string_param(&body, "search_in");
    let fetch_mode = get_optional_string_param(&body, "fetchMode");
    let sort = get_optional_string_param(&body, "sort");
    // 前端已查询过 topic 详情时可透传分区列表，省掉一次 fetch_metadata
    let partitions_hint: Option<Vec<i32>> =
        body.get("partitions")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_i64().map(|n| n as i32))
                    .filter(|p| *p >= 0)
                    .collect()
            });

    // 首先确保集群客户端已创建
    let config = ensure_cluster_client(&state, &cluster_id).await?;
    let max_msgs = limit.or(max_messages).unwrap_or(100);
    let search_enabled = search.as_deref().is_some_and(|keyword| !keyword.is_empty());
    let max_msgs = if search_enabled { max_msgs.max(1) } else { max_msgs };
    let search_options = if search_enabled {
        Some(SearchOptions::from_body(&body, max_msgs)?)
    } else {
        None
    };
    let browse_options = if search_enabled {
        None
    } else {
        BrowseOptions::from_body(&body, max_msgs)?
    };

    // Schema Registry 配置：流式列表与非流式一致解码 Avro/Protobuf
    let schema_info = {
        let pool = state.get_pool();
        let cfg = SchemaRegistryStore::get_config(&pool, &cluster_id)
            .await
            .ok()
            .flatten();
        if cfg.is_some() {
            SchemaStore::get_latest_schema(&pool, &cluster_id, &topic)
                .await
                .ok()
                .flatten()
                .map(|s| (s.schema_type, s.schema_json))
        } else {
            None
        }
    };

    let (tx, rx) = mpsc::channel::<StreamEvent>(100);
    let brokers = config.brokers.clone();
    let cancel_token_clone = cancel_token.clone();
    let query_permit = tokio::select! {
        biased;
        _ = cancel_token.cancelled() => {
            return Err(AppError::BadRequest("Message query cancelled".to_string()));
        }
        permit = MESSAGE_QUERY_SEMAPHORE.acquire() => {
            permit.map_err(|e| AppError::Internal(format!("Message query semaphore closed: {}", e)))?
        }
    };

    // 在后台任务中执行消息获取和流式发送；permit 随任务持有到 complete/error。
    tokio::spawn(async move {
        let _query_permit = query_permit;
        let result = fetch_messages_streaming_sse(
            &brokers,
            &topic,
            partition,
            offset,
            max_msgs,
            start_time,
            end_time,
            search,
            search_in,
            fetch_mode.as_deref(),
            sort.as_deref(),
            partitions_hint,
            schema_info,
            search_options,
            browse_options,
            tx.clone(),
            cancel_token_clone,
        )
        .await;

        match result {
            Ok(outcome) => {
                let _ = tx
                    .send(StreamEvent::new(
                        "complete",
                        serde_json::json!({
                            "actual_total": outcome.sent,
                            "search": outcome.search,
                            "browse": outcome.browse,
                        }),
                    ))
                    .await;
            }
            Err(e) => {
                // 发送错误
                let error_json = serde_json::json!({"error": e.to_string()});
                let _ = tx.send(StreamEvent::new("error", error_json)).await;
            }
        }
    });

    Ok(rx)
}

// Dispatch function
pub async fn dispatch_request(method: &str, state: AppState, body: Value) -> Result<Value> {
    match method {
        // Health
        "health" => handle_health().await,

        // Cluster
        "cluster.list" => handle_cluster_list(state, body).await,
        "cluster.get" => handle_cluster_get(state, body).await,
        "cluster.create" => handle_cluster_create(state, body).await,
        "cluster.update" => handle_cluster_update(state, body).await,
        "cluster.delete" => handle_cluster_delete(state, body).await,
        "cluster.test" => handle_cluster_test(state, body).await,
        "cluster.test_config" => handle_cluster_test_with_config(state, body).await,
        "cluster.stats" => handle_cluster_stats(state, body).await,

        // Cluster Group
        "cluster_group.list" => handle_cluster_group_list(state).await,
        "cluster_group.get" => handle_cluster_group_get(state, body).await,
        "cluster_group.create" => handle_cluster_group_create(state, body).await,
        "cluster_group.update" => handle_cluster_group_update(state, body).await,
        "cluster_group.delete" => handle_cluster_group_delete(state, body).await,
        "cluster_group.clusters" => handle_cluster_group_clusters(state, body).await,
        "cluster_group.assign_cluster" => handle_cluster_group_assign_cluster(state, body).await,

        // Topic
        "topic.list" => handle_topic_list(state, body).await,
        "topic.list_with_cluster" => handle_topic_list_with_cluster(state, body).await,
        "topic.get" => handle_topic_get(state, body).await,
        "topic.create" => handle_topic_create(state, body).await,
        "topic.delete" => handle_topic_delete(state, body).await,
        "topic.batch_create" => handle_topic_batch_create(state, body).await,
        "topic.batch_delete" => handle_topic_batch_delete(state, body).await,
        "topic.delete_all" => handle_topic_delete_all(state, body).await,
        "topic.offsets" => handle_topic_offsets(state, body).await,
        "topic.config_get" => handle_topic_config_get(state, body).await,
        "topic.config_alter" => handle_topic_config_alter(state, body).await,
        "topic.partitions_add" => handle_topic_partitions_add(state, body).await,
        "topic.partition.watermarks" => handle_topic_partition_watermarks(state, body).await,
        "topic.throughput" => handle_topic_throughput(state, body).await,
        "topic.refresh" => handle_topic_refresh(state, body).await,
        "refresh.status" => handle_refresh_status(state).await,
        "topic.saved" => handle_topic_saved(state, body).await,
        "topic.search" => handle_topic_search(state, body).await,
        "topic.count" => handle_topic_count(state, body).await,
        "topic.cleanup_orphans" => handle_topic_cleanup_orphans(state, body).await,

        // Message
        "message.list" => handle_message_list(state, body).await,
        "message.get" => handle_message_get(state, body).await,
        "message.send" => handle_message_send(state, body).await,
        "message.export" => handle_message_export(state, body).await,

        // Cluster Connection
        "connection.list" => handle_connection_list(state).await,
        "connection.get" => handle_connection_get(state, body).await,
        "connection.disconnect" => handle_connection_disconnect(state, body).await,
        "connection.reconnect" => handle_connection_reconnect(state, body).await,
        "connection.health_check" => handle_connection_health_check(state, body).await,
        "connection.metrics" => handle_connection_metrics(state, body).await,
        "connection.batch_disconnect" => handle_connection_batch_disconnect(state, body).await,
        "connection.batch_reconnect" => handle_connection_batch_reconnect(state, body).await,

        // Settings
        "settings.get" => handle_settings_get(state, body).await,
        "settings.update" => handle_settings_update(state, body).await,
        "settings.export" => handle_settings_export(state).await,
        "settings.import" => handle_settings_import(state, body).await,

        // App
        "app.version" => handle_app_version().await,
        "app.logs" => handle_app_logs().await,
        "app.logs.clear" => handle_app_logs_clear().await,

        // JSON Highlight Templates
        "json_highlight.list" => handle_json_highlight_list(state).await,
        "json_highlight.get_current" => handle_json_highlight_get_current(state).await,
        "json_highlight.set_current" => handle_json_highlight_set_current(state, body).await,
        "json_highlight.create" => handle_json_highlight_create(state, body).await,
        "json_highlight.update" => handle_json_highlight_update(state, body).await,
        "json_highlight.delete" => handle_json_highlight_delete(state, body).await,

        // Topic Template
        "template.list" => handle_template_list(state).await,
        "template.get" => handle_template_get(state, body).await,
        "template.create" => handle_template_create(state, body).await,
        "template.update" => handle_template_update(state, body).await,
        "template.delete" => handle_template_delete(state, body).await,
        "template.presets" => handle_template_presets().await,
        "template.create_topic" => handle_template_create_topic(state, body).await,

        // Favorite
        "favorite.group.list" => handle_favorite_group_list(state).await,
        "favorite.group.create" => handle_favorite_group_create(state, body).await,
        "favorite.group.get" => handle_favorite_group_get(state, body).await,
        "favorite.group.update" => handle_favorite_group_update(state, body).await,
        "favorite.group.delete" => handle_favorite_group_delete(state, body).await,
        "favorite.list" => handle_favorite_list(state).await,
        "favorite.create" => handle_favorite_create(state, body).await,
        "favorite.get" => handle_favorite_get(state, body).await,
        "favorite.update" => handle_favorite_update(state, body).await,
        "favorite.delete" => handle_favorite_delete(state, body).await,
        "favorite.check" => handle_favorite_check(state, body).await,
        "favorite.delete_by_topic" => handle_favorite_delete_by_topic(state, body).await,

        // Topic History
        "topic_history.list" => handle_topic_history_list(state, body).await,
        "topic_history.record" => handle_topic_history_record(state, body).await,
        "topic_history.delete" => handle_topic_history_delete(state, body).await,
        "topic_history.delete_by_topic" => handle_topic_history_delete_by_topic(state, body).await,
        "topic_history.clear" => handle_topic_history_clear(state).await,

        // Sent Message History
        "sent_message.list" => handle_sent_message_list(state, body).await,
        "sent_message.record" => handle_sent_message_record(state, body).await,
        "sent_message.delete" => handle_sent_message_delete(state, body).await,
        "sent_message.clear" => handle_sent_message_clear(state).await,

        // Consumer Group
        "consumer_group.list" => handle_consumer_group_list(state, body).await,
        "consumer_group.list_by_topic" => handle_consumer_group_list_by_topic(state, body).await,
        "consumer_group.get" => handle_consumer_group_get(state, body).await,
        "consumer_group.offsets" => handle_consumer_group_offsets(state, body).await,
        "consumer_group.refresh" => handle_consumer_group_refresh(state, body).await,
        "consumer_group.saved" => handle_consumer_group_saved(state, body).await,
        "consumer_group.reset_offset" => handle_consumer_group_reset_offset(state, body).await,
        "consumer_group.delete" => handle_consumer_group_delete(state, body).await,

        // Schema Registry
        "schema_registry.config.get" => crate::api_schema_registry::handle_config_get(state, body).await,
        "schema_registry.config.save" => crate::api_schema_registry::handle_config_save(state, body).await,
        "schema_registry.config.delete" => crate::api_schema_registry::handle_config_delete(state, body).await,
        "schema_registry.config.test" => crate::api_schema_registry::handle_config_test(state, body).await,
        "schema_registry.subject.list" => crate::api_schema_registry::handle_subject_list(state, body).await,
        "schema_registry.version.list" => crate::api_schema_registry::handle_version_list(state, body).await,
        "schema_registry.get" => crate::api_schema_registry::handle_schema_get(state, body).await,
        "schema_registry.get_latest" => crate::api_schema_registry::handle_schema_get_latest(state, body).await,
        "schema_registry.register" => crate::api_schema_registry::handle_schema_register(state, body).await,
        "schema_registry.compatibility.test" => crate::api_schema_registry::handle_compatibility_test(state, body).await,
        "schema_registry.compatibility.get" => crate::api_schema_registry::handle_compatibility_get(state, body).await,
        "schema_registry.compatibility.set" => crate::api_schema_registry::handle_compatibility_set(state, body).await,
        "schema_registry.list" => crate::api_schema_registry::handle_schema_list(state, body).await,
        "schema_registry.delete" => crate::api_schema_registry::handle_schema_delete(state, body).await,

        // Telemetry
        "telemetry.check_connection" => handle_telemetry_check_connection(state).await,
        "telemetry.report" => handle_telemetry_report(state).await,
        "telemetry.submit_feedback" => handle_telemetry_submit_feedback(state, body).await,

        _ => Err(AppError::BadRequest(format!("Unknown method: {}", method))),
    }
}

// ==================== Health ====================

async fn handle_health() -> Result<Value> {
    Ok(serde_json::json!({
        "status": "healthy",
        "version": env!("CARGO_PKG_VERSION")
    }))
}

// ==================== App ====================

async fn handle_app_version() -> Result<Value> {
    Ok(serde_json::json!({
        "version": env!("CARGO_PKG_VERSION")
    }))
}

async fn handle_app_logs() -> Result<Value> {
    use std::fs;
    use crate::utils::app_log_path;

    let log_path = app_log_path();

    let logs_content = fs::read_to_string(&log_path).unwrap_or_default();

    Ok(serde_json::json!({
        "logs": logs_content,
        "log_file": log_path.to_string_lossy()
    }))
}

async fn handle_app_logs_clear() -> Result<Value> {
    use std::fs;
    use dirs::cache_dir;
    use std::path::PathBuf;

    // 清空 Tauri 日志文件
    let tauri_log_path = cache_dir()
        .map(|d| d.join("kafka-manager").join("kafka-manager.log"))
        .unwrap_or_else(|| PathBuf::from("/tmp/kafka-manager.log"));
    let _ = fs::write(&tauri_log_path, "");

    // 清空 Rolling 日志目录中的所有文件
    let log_dir = cache_dir()
        .map(|d| d.join("kafka-manager").join("logs"))
        .unwrap_or_else(|| PathBuf::from("/tmp/kafka-manager/logs"));

    if let Ok(entries) = fs::read_dir(&log_dir) {
        for entry in entries.filter_map(|e| e.ok()) {
            let path = entry.path();
            if path.is_file() {
                let _ = fs::remove_file(path);
            }
        }
    }

    Ok(serde_json::json!({
        "success": true
    }))
}

// ==================== Cluster ====================

async fn handle_cluster_list(state: AppState, body: Value) -> Result<Value> {
    let group_id = get_i64_param_opt(&body, "group_id");
    let search = get_string_param_opt(&body, "search");

    let clusters = ClusterStore::list(state.db.inner(), group_id, search).await?;

    let cluster_infos: Vec<Value> = clusters
        .into_iter()
        .map(|c| {
            serde_json::json!({
                "id": c.id,
                "name": c.name,
                "brokers": c.brokers,
                "request_timeout_ms": c.request_timeout_ms,
                "operation_timeout_ms": c.operation_timeout_ms,
                "group_id": c.group_id,
                "created_at": c.created_at,
                "updated_at": c.updated_at,
            })
        })
        .collect();

    Ok(serde_json::json!(cluster_infos))
}

async fn handle_cluster_get(state: AppState, body: Value) -> Result<Value> {
    let id = get_i64_param(&body, "id")?;
    let cluster = ClusterStore::get(state.db.inner(), id).await?;

    Ok(serde_json::json!({
        "id": cluster.id,
        "name": cluster.name,
        "brokers": cluster.brokers,
        "request_timeout_ms": cluster.request_timeout_ms,
        "operation_timeout_ms": cluster.operation_timeout_ms,
        "group_id": cluster.group_id,
        "created_at": cluster.created_at,
        "updated_at": cluster.updated_at,
    }))
}

async fn handle_cluster_create(state: AppState, body: Value) -> Result<Value> {
    let name = get_string_param(&body, "name")?;
    let brokers = get_string_param(&body, "brokers")?;
    let request_timeout_ms = get_optional_i64_param(&body, "request_timeout_ms").unwrap_or(5000);
    let operation_timeout_ms = get_optional_i64_param(&body, "operation_timeout_ms").unwrap_or(5000);
    let group_id = get_optional_i64_param(&body, "group_id");

    // Check if name exists
    if let Some(_existing) = ClusterStore::get_by_name(state.db.inner(), &name).await? {
        return Err(AppError::BadRequest(format!(
            "Cluster name '{}' already exists",
            name
        )));
    }

    let req = CreateClusterRequest {
        name: name.clone(),
        brokers,
        request_timeout_ms,
        operation_timeout_ms,
        group_id,
    };

    let cluster = ClusterStore::create(state.db.inner(), &req).await?;

    // Incremental: add only the new cluster without rebuilding all connections
    add_client_for_cluster(&state, &cluster.name, KafkaConfig {
        brokers: cluster.brokers.clone(),
        request_timeout_ms: cluster.request_timeout_ms as u32,
        operation_timeout_ms: cluster.operation_timeout_ms as u32,
    }).await?;

    Ok(serde_json::json!({
        "id": cluster.id,
        "name": cluster.name,
        "brokers": cluster.brokers,
        "request_timeout_ms": cluster.request_timeout_ms,
        "operation_timeout_ms": cluster.operation_timeout_ms,
        "group_id": cluster.group_id,
        "created_at": cluster.created_at,
        "updated_at": cluster.updated_at,
    }))
}

async fn handle_cluster_update(state: AppState, body: Value) -> Result<Value> {
    let id = get_i64_param(&body, "id")?;
    let name = get_optional_string_param(&body, "name");
    let brokers = get_optional_string_param(&body, "brokers");
    let request_timeout_ms = get_optional_i64_param(&body, "request_timeout_ms");
    let operation_timeout_ms = get_optional_i64_param(&body, "operation_timeout_ms");
    let group_id = get_nullable_i64_param(&body, "group_id");

    let old_cluster = ClusterStore::get(state.db.inner(), id).await?;

    // If name changed, check new name exists
    if let Some(ref new_name) = name {
        if new_name != &old_cluster.name {
            if let Some(_existing) = ClusterStore::get_by_name(state.db.inner(), new_name).await? {
                return Err(AppError::BadRequest(format!(
                    "Cluster name '{}' already exists",
                    new_name
                )));
            }
        }
    }

    let req = UpdateClusterRequest {
        name,
        brokers,
        request_timeout_ms,
        operation_timeout_ms,
        group_id,
    };

    let cluster = ClusterStore::update(state.db.inner(), id, &req).await?;

    // Incremental: reconnect only the updated cluster without rebuilding all connections
    reconnect_client_for_cluster(&state, &cluster.name, KafkaConfig {
        brokers: cluster.brokers.clone(),
        request_timeout_ms: cluster.request_timeout_ms as u32,
        operation_timeout_ms: cluster.operation_timeout_ms as u32,
    }).await?;

    Ok(serde_json::json!({
        "id": cluster.id,
        "name": cluster.name,
        "brokers": cluster.brokers,
        "request_timeout_ms": cluster.request_timeout_ms,
        "operation_timeout_ms": cluster.operation_timeout_ms,
        "group_id": cluster.group_id,
        "created_at": cluster.created_at,
        "updated_at": cluster.updated_at,
    }))
}

async fn handle_cluster_delete(state: AppState, body: Value) -> Result<Value> {
    let id = get_i64_param(&body, "id")?;

    // 获取集群信息
    let cluster = ClusterStore::get(state.db.inner(), id).await?;
    let cluster_name = cluster.name.clone();

    // 删除该集群下的所有关联数据（按依赖顺序）
    // 1. 删除 Topic 收藏
    sqlx::query("DELETE FROM favorite_items WHERE cluster_id = ?")
        .bind(&cluster_name)
        .execute(state.db.inner())
        .await?;

    // 2. 删除 Topic 浏览历史
    sqlx::query("DELETE FROM topic_history WHERE cluster_id = ?")
        .bind(&cluster_name)
        .execute(state.db.inner())
        .await?;

    // 3. 删除 Topic 发送历史
    sqlx::query("DELETE FROM sent_messages WHERE cluster_id = ?")
        .bind(&cluster_name)
        .execute(state.db.inner())
        .await?;

    // 4. 删除 Consumer Group 元数据和 Offset
    sqlx::query("DELETE FROM consumer_group_offsets WHERE cluster_id = ?")
        .bind(&cluster_name)
        .execute(state.db.inner())
        .await?;
    sqlx::query("DELETE FROM consumer_group_metadata WHERE cluster_id = ?")
        .bind(&cluster_name)
        .execute(state.db.inner())
        .await?;

    // 5. 删除 Schema Registry 配置和 Schema 缓存
    sqlx::query("DELETE FROM schema_registry_configs WHERE cluster_id = ?")
        .bind(&cluster_name)
        .execute(state.db.inner())
        .await?;
    sqlx::query("DELETE FROM schemas WHERE cluster_id = ?")
        .bind(&cluster_name)
        .execute(state.db.inner())
        .await?;

    // 6. 删除资源标签
    sqlx::query("DELETE FROM resource_tags WHERE cluster_id = ?")
        .bind(&cluster_name)
        .execute(state.db.inner())
        .await?;

    // 删除集群
    ClusterStore::delete(state.db.inner(), id).await?;

    // 重新加载 Kafka 客户端
    reload_clients(&state).await?;

    // 删除本地缓存的 Topic 元数据
    sqlx::query("DELETE FROM topic_metadata WHERE cluster_id = ?")
        .bind(&cluster_name)
        .execute(state.db.inner())
        .await?;

    Ok(serde_json::json!({ "success": true }))
}

async fn handle_cluster_test(state: AppState, body: Value) -> Result<Value> {
    let id = get_i64_param(&body, "id")?;
    let (success, error_msg) = ClusterStore::test_connection(state.db.inner(), id).await?;

    Ok(serde_json::json!({
        "success": success,
        "error": error_msg
    }))
}

/// Test cluster connection with temporary configuration (without saving to database)
async fn handle_cluster_test_with_config(_state: AppState, body: Value) -> Result<Value> {
    let brokers = get_string_param(&body, "brokers")?;
    let request_timeout_ms = get_optional_i64_param(&body, "request_timeout_ms").unwrap_or(5000);
    let operation_timeout_ms = get_optional_i64_param(&body, "operation_timeout_ms").unwrap_or(5000);

    use crate::config::KafkaConfig;
    use crate::kafka::{KafkaAdmin, test_brokers_connectivity};

    // 1. 先用 TCP 快速探测 broker 是否可达（控制 DNS + TCP 超时）
    let tcp_timeout = std::cmp::min(request_timeout_ms as u64, 5000);
    if !test_brokers_connectivity(&brokers, tcp_timeout).await {
        return Ok(serde_json::json!({
            "success": false,
            "error": format!("无法连接到 broker: {}", brokers)
        }));
    }

    // 2. TCP 连通后再做 Kafka 协议级验证
    let config = KafkaConfig {
        brokers,
        request_timeout_ms: request_timeout_ms as u32,
        operation_timeout_ms: operation_timeout_ms as u32,
    };

    match KafkaAdmin::new(&config) {
        Ok(admin) => {
            match admin.list_topics() {
                Ok(_) => Ok(serde_json::json!({ "success": true })),
                Err(e) => Ok(serde_json::json!({
                    "success": false,
                    "error": format!("Connected, but failed to list topics: {}", e)
                })),
            }
        }
        Err(e) => Ok(serde_json::json!({
            "success": false,
            "error": format!("Failed to create connection: {}", e)
        })),
    }
}

async fn handle_cluster_stats(state: AppState, body: Value) -> Result<Value> {
    let cluster_id = get_string_param(&body, "cluster_id")?;

    let clients = state.get_clients();
    let admin = clients
        .get_admin(&cluster_id)
        .ok_or_else(|| AppError::NotConnected(format!("Cluster '{}' is not connected", cluster_id)))?;

    // 使用 5 秒超时限制 Kafka 操作
    let timeout_duration = std::time::Duration::from_secs(5);

    // 在阻塞线程中执行所有 Kafka 操作
    let admin = admin.clone();
    let result = tokio::time::timeout(timeout_duration, tokio::task::spawn_blocking(move || -> Result<(crate::kafka::admin::ClusterInfo, Vec<String>, i32, i32, std::collections::HashMap<i32, i32>, std::collections::HashMap<i32, i32>)> {
        // 获取集群信息
        let cluster_info = admin.get_cluster_info()?;

        // 获取所有 topic 的分区信息
        let topics = admin.list_topics()?;
        let mut partition_count = 0;
        let mut under_replicated = 0;
        // 预分配 HashMap 容量：估计 broker 数量 = sqrt(分区数)
        let estimated_brokers = 4;
        let mut broker_leader_counts: std::collections::HashMap<i32, i32> = std::collections::HashMap::with_capacity(estimated_brokers);
        let mut broker_replica_counts: std::collections::HashMap<i32, i32> = std::collections::HashMap::with_capacity(estimated_brokers);

        for topic in &topics {
            let topic_info = admin.get_topic_info(topic)?;
            for partition in &topic_info.partitions {
                partition_count += 1;

                // 检查是否未完全复制
                if partition.isr.len() < partition.replicas.len() {
                    under_replicated += 1;
                }

                // 统计 leader 和 replica
                let leader = partition.leader;
                *broker_leader_counts.entry(leader).or_insert(0) += 1;
                for replica in &partition.replicas {
                    *broker_replica_counts.entry(*replica).or_insert(0) += 1;
                }
            }
        }

        Ok((cluster_info, topics, partition_count, under_replicated, broker_leader_counts, broker_replica_counts))
    }))
    .await;

    // 如果超时或失败，返回空数据
    let (cluster_info, topics, partition_count, under_replicated, broker_leader_counts, broker_replica_counts) = match result {
        Ok(Ok(Ok(data))) => data,
        Ok(Ok(Err(e))) => {
            tracing::warn!("Failed to get cluster stats for '{}': {}", cluster_id, e);
            return Ok(serde_json::json!({
                "cluster_id": cluster_id,
                "broker_count": 0,
                "controller_id": null,
                "topic_count": 0,
                "partition_count": 0,
                "under_replicated_partitions": 0,
                "consumer_group_count": 0,
                "total_lag": 0,
                "broker_stats": [],
                "error": format!("Failed to connect: {}", e),
            }));
        }
        Ok(Err(e)) => {
            tracing::warn!("Task failed for cluster '{}': {}", cluster_id, e);
            return Ok(serde_json::json!({
                "cluster_id": cluster_id,
                "broker_count": 0,
                "controller_id": null,
                "topic_count": 0,
                "partition_count": 0,
                "under_replicated_partitions": 0,
                "consumer_group_count": 0,
                "total_lag": 0,
                "broker_stats": [],
                "error": format!("Task failed: {}", e),
            }));
        }
        Err(_) => {
            tracing::warn!("Timeout getting cluster stats for '{}'", cluster_id);
            return Ok(serde_json::json!({
                "cluster_id": cluster_id,
                "broker_count": 0,
                "controller_id": null,
                "topic_count": 0,
                "partition_count": 0,
                "under_replicated_partitions": 0,
                "consumer_group_count": 0,
                "total_lag": 0,
                "broker_stats": [],
                "error": "Timeout connecting to cluster",
            }));
        }
    };

    // 构建 broker 统计
    let broker_stats: Vec<Value> = cluster_info
        .brokers
        .iter()
        .map(|b| {
            let is_controller = cluster_info.controller_id == Some(b.id);
            serde_json::json!({
                "id": b.id,
                "host": b.host.clone(),
                "port": b.port,
                "is_controller": is_controller,
                "leader_partitions": *broker_leader_counts.get(&b.id).unwrap_or(&0),
                "replica_partitions": *broker_replica_counts.get(&b.id).unwrap_or(&0),
            })
        })
        .collect();

    // 注意：由于 rdkafka 限制，consumer group 数量暂时返回 0
    // 实际应用中可以通过 offsets topic 来估算
    let consumer_group_count = 0;
    let total_lag = 0;

    Ok(serde_json::json!({
        "cluster_id": cluster_id,
        "broker_count": cluster_info.brokers.len(),
        "controller_id": cluster_info.controller_id,
        "topic_count": topics.len(),
        "partition_count": partition_count,
        "under_replicated_partitions": under_replicated,
        "consumer_group_count": consumer_group_count,
        "total_lag": total_lag,
        "broker_stats": broker_stats,
    }))
}

/// Incremental: add a single cluster's clients without rebuilding all connections
async fn add_client_for_cluster(state: &AppState, cluster_name: &str, config: KafkaConfig) -> Result<()> {
    use crate::db::topic::TopicStore;

    let current_clients = state.get_clients();
    let new_clients = current_clients.with_added_cluster(cluster_name, &config)?;
    state.set_clients(new_clients);

    // Sync topics in background
    let db = state.db.inner().clone();
    let cluster_name_owned = cluster_name.to_string();
    if let Some(admin) = state.get_clients().get_admin(cluster_name) {
        let admin = admin.clone();
        tokio::spawn(async move {
            match tokio::task::spawn_blocking(move || admin.list_topics()).await {
                Ok(Ok(topics)) => {
                    let _ = TopicStore::sync_topics(&db, &cluster_name_owned, &topics).await;
                    tracing::info!("Synced {} topics for new cluster '{}'", topics.len(), cluster_name_owned);
                }
                Ok(Err(e)) => {
                    tracing::warn!("Failed to list topics for cluster '{}': {}", cluster_name_owned, e);
                }
                Err(e) => {
                    tracing::warn!("Topic list task panicked for cluster '{}': {}", cluster_name_owned, e);
                }
            }
        });
    }

    tracing::info!("Added Kafka client for cluster '{}'", cluster_name);
    Ok(())
}

/// Incremental: reconnect a single cluster's clients without rebuilding all connections
async fn reconnect_client_for_cluster(state: &AppState, cluster_name: &str, config: KafkaConfig) -> Result<()> {
    use crate::db::topic::TopicStore;

    let current_clients = state.get_clients();
    let new_clients = current_clients.reconnect_cluster(cluster_name, &config)?;
    state.set_clients(new_clients);

    // Sync topics in background
    let db = state.db.inner().clone();
    let cluster_name_owned = cluster_name.to_string();
    if let Some(admin) = state.get_clients().get_admin(cluster_name) {
        let admin = admin.clone();
        tokio::spawn(async move {
            match tokio::task::spawn_blocking(move || admin.list_topics()).await {
                Ok(Ok(topics)) => {
                    let _ = TopicStore::sync_topics(&db, &cluster_name_owned, &topics).await;
                    tracing::info!("Synced {} topics for reconnected cluster '{}'", topics.len(), cluster_name_owned);
                }
                Ok(Err(e)) => {
                    tracing::warn!("Failed to list topics for cluster '{}': {}", cluster_name_owned, e);
                }
                Err(e) => {
                    tracing::warn!("Topic list task panicked for cluster '{}': {}", cluster_name_owned, e);
                }
            }
        });
    }

    tracing::info!("Reconnected Kafka client for cluster '{}'", cluster_name);
    Ok(())
}

async fn reload_clients(state: &AppState) -> Result<()> {

    // Get all clusters from database
    let clusters = ClusterStore::list(state.db.inner(), None, None).await?;

    let mut new_clusters = std::collections::HashMap::with_capacity(clusters.len());
    for cluster in &clusters {
        new_clusters.insert(
            cluster.name.clone(),
            KafkaConfig {
                brokers: cluster.brokers.clone(),
                request_timeout_ms: cluster.request_timeout_ms as u32,
                operation_timeout_ms: cluster.operation_timeout_ms as u32,
            },
        );
    }

    // Create new KafkaClients
    let new_clients = crate::kafka::KafkaClients::new(&new_clusters)?;

    // Clone clients for background sync before moving
    let clients_for_sync = new_clients.clone();

    // Update the state with new clients
    state.set_clients(new_clients);

    let db_pool = state.db.clone();
    let cluster_names: Vec<String> = clusters.iter().map(|c| c.name.clone()).collect();

    // Spawn background task for topic sync to avoid blocking the response
    tokio::spawn(async move {
        for cluster_name in cluster_names {
            let db = db_pool.inner();
            if let Some(admin) = clients_for_sync.get_admin(&cluster_name) {
                // Use spawn_blocking for synchronous list_topics
                let admin_clone = admin.clone();
                match tokio::task::spawn_blocking(move || admin_clone.list_topics())
                    .await
                {
                    Ok(Ok(topics)) => {
                        let _ = TopicStore::sync_topics(db, &cluster_name, &topics).await;
                        tracing::info!(
                            "Synced {} topics for cluster '{}'",
                            topics.len(),
                            cluster_name
                        );
                    }
                    Ok(Err(e)) => {
                        tracing::warn!("Failed to list topics for cluster '{}': {}", cluster_name, e);
                    }
                    Err(e) => {
                        tracing::warn!("Topic list task panicked for cluster '{}': {}", cluster_name, e);
                    }
                }
            }
            // Small delay between clusters to avoid overwhelming
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    });

    tracing::info!("Reloaded Kafka clients (topic sync in background)");

    Ok(())
}

// ==================== Topic ====================

async fn handle_topic_list(state: AppState, body: Value) -> Result<Value> {
    // cluster_id is optional - when not provided, fetch topics from all clusters
    let cluster_id = body.get("cluster_id").and_then(|v| v.as_str()).map(|s| s.to_string());

    // When cluster_id is not provided, fetch topics from all clusters
    let cluster_id = match cluster_id {
        Some(id) => id,
        None => return handle_topic_list_all_clusters(state).await,
    };

    // 首先尝试从数据库获取（最快）
    let db_topics = TopicStore::list_by_cluster(state.db.inner(), &cluster_id).await.ok();

    // 从数据库获取（纯读，不触发 Kafka 同步）
    if let Some(topics) = db_topics {
        if !topics.is_empty() {
            let topic_names: Vec<String> = topics.into_iter().map(|t| t.topic_name).collect();
            return Ok(serde_json::json!({ "topics": topic_names }));
        }
    }

    // 数据库没有数据，从 Kafka 获取
    sync_topics_from_kafka(state, &cluster_id).await
}

/// Fetch topics with cluster info from all clusters
async fn handle_topic_list_with_cluster(state: AppState, body: Value) -> Result<Value> {
    use crate::db::cluster::ClusterStore;

    // Use Vec of {name, cluster} objects
    #[derive(serde::Serialize)]
    struct TopicWithCluster {
        name: String,
        cluster: String,
    }

    // Check if cluster_ids array is provided (for multi-cluster selection)
    let cluster_ids: Option<Vec<String>> = body.get("cluster_ids").and_then(|v| v.as_array()).map(|arr| {
        arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect()
    });

    // Check if a specific cluster_id is provided (single cluster, for backward compatibility)
    let cluster_id = body.get("cluster_id").and_then(|v| v.as_str()).map(|s| s.to_string());

    // Get pagination parameters (default: offset=0, limit=10000)
    let offset = body.get("offset").and_then(|v| v.as_i64()).unwrap_or(0) as usize;
    let limit = body.get("limit").and_then(|v| v.as_i64()).unwrap_or(10000) as usize;

    // Get search query parameter
    let search_query = body.get("search").and_then(|v| v.as_str()).map(|s| s.to_string());

    // Determine which clusters to fetch topics from (for non-search mode)
    let clusters_to_fetch: Vec<(i64, String)> = if let Some(ref ids) = cluster_ids {
        // Multi-cluster selection: fetch topics from specified cluster IDs
        if ids.is_empty() {
            // Empty array means "all clusters"
            ClusterStore::list(state.db.inner(), None, None).await.ok().unwrap_or_default()
                .into_iter().map(|c| (c.id, c.name)).collect()
        } else {
            // Fetch only specified clusters
            let mut result = Vec::with_capacity(ids.len());
            for id in ids {
                if let Ok(Some(cluster)) = ClusterStore::get_by_name(state.db.inner(), id).await {
                    result.push((cluster.id, cluster.name.clone()));
                }
            }
            result
        }
    } else if let Some(ref id) = cluster_id {
        // Single cluster selection (backward compatibility)
        if let Ok(Some(cluster)) = ClusterStore::get_by_name(state.db.inner(), id).await {
            vec![(cluster.id, cluster.name.clone())]
        } else {
            vec![]
        }
    } else {
        // No cluster selection - fetch from all clusters
        ClusterStore::list(state.db.inner(), None, None).await.ok().unwrap_or_default()
            .into_iter().map(|c| (c.id, c.name)).collect()
    };

    // If search query is provided, use database search with filter
    if let Some(query) = search_query.filter(|q| !q.is_empty()) {
        // Convert cluster_ids for search: empty or None means all clusters
        let search_cluster_ids: Vec<String> = cluster_ids
            .as_ref()
            .map(|ids| {
                if ids.is_empty() {
                    Vec::new() // Empty means all clusters
                } else {
                    ids.clone()
                }
            })
            .unwrap_or_default();

        let (topics, total) = TopicStore::search_topics_with_filter(
            state.db.inner(),
            &query,
            &search_cluster_ids,
            offset as u32,
            limit as u32,
        ).await?;

        let all_topics: Vec<TopicWithCluster> = topics
            .into_iter()
            .map(|t| TopicWithCluster {
                name: t.topic_name,
                cluster: t.cluster_id,
            })
            .collect();

        let end = (offset + limit).min(total as usize);
        let has_more = end < total as usize;

        return Ok(serde_json::json!({
            "topics": all_topics,
            "total": total,
            "offset": offset,
            "limit": limit,
            "has_more": has_more
        }));
    }

    // No search query - use database-level sorting and pagination
    // 不再将所有 topic 加载到内存中排序，改为在数据库层面完成
    let cluster_names: Vec<String> = clusters_to_fetch.iter().map(|(_, n)| n.clone()).collect();

    let total = if cluster_names.is_empty() {
        0
    } else {
        TopicStore::count_by_clusters(state.db.inner(), &cluster_names).await.unwrap_or(0)
    };

    let paginated_topics = if total > 0 && offset < total as usize {
        TopicStore::list_by_clusters_with_pagination(
            state.db.inner(),
            &cluster_names,
            offset as u32,
            limit as u32,
        ).await.unwrap_or_default()
            .into_iter()
            .map(|(name, cluster)| TopicWithCluster { name, cluster })
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };

    let end = (offset + limit).min(total as usize);

    Ok(serde_json::json!({
        "topics": paginated_topics,
        "total": total,
        "offset": offset,
        "limit": limit,
        "has_more": end < total as usize
    }))
}

/// Fetch topics from all clusters
async fn handle_topic_list_all_clusters(state: AppState) -> Result<Value> {
    use crate::db::cluster::ClusterStore;

    // Get all clusters from database
    let clusters = ClusterStore::list(state.db.inner(), None, None).await?;

    let mut all_topics: Vec<String> = Vec::with_capacity(clusters.len() * 50);

    // Fetch topics from each cluster
    for cluster in clusters {
        let cluster_name = &cluster.name;

        if let Ok(topics) = TopicStore::list_by_cluster(state.db.inner(), cluster_name).await {
            for topic in topics {
                all_topics.push(topic.topic_name);
            }
        }
    }

    // Remove duplicates and sort
    all_topics.sort();
    all_topics.dedup();

    Ok(serde_json::json!({ "topics": all_topics }))
}

/// 从 Kafka 同步主题列表到数据库，并返回结果
async fn sync_topics_from_kafka(state: AppState, cluster_id: &str) -> Result<Value> {
    let admin = get_or_create_admin_client(&state, cluster_id).await?;

    // Use spawn_blocking to avoid blocking async runtime
    // Add retry logic for initial connection establishment
    let mut last_error = None;
    for attempt in 0..3 {
        let admin_clone = admin.clone();
        let result = tokio::task::spawn_blocking(move || admin_clone.list_topics())
            .await
            .map_err(|e| AppError::Internal(format!("Task join error: {}", e)))?;

        match result {
            Ok(topics) => {
                // 同步到数据库
                let _ = TopicStore::sync_topics(state.db.inner(), cluster_id, &topics).await;

                return Ok(serde_json::json!({ "topics": topics }));
            }
            Err(e) => {
                last_error = Some(e);
                if attempt < 2 {
                    // Wait before retry (initial connection may need time to establish)
                    let wait_ms = 200 * (attempt + 1) as u64;
                    tracing::warn!("list_topics failed (attempt {}), retrying in {}ms: {}", attempt + 1, wait_ms, last_error.as_ref().map(|e| format!("{}", e)).unwrap_or_default());
                    tokio::time::sleep(std::time::Duration::from_millis(wait_ms)).await;
                }
            }
        }
    }

    last_error.map_or_else(
        || Err(AppError::Internal("Unknown error occurred".to_string())),
        Err
    )
}

async fn handle_topic_get(state: AppState, body: Value) -> Result<Value> {
    let cluster_id = get_string_param(&body, "cluster_id")?;
    let name = get_string_param(&body, "name")?;

    let admin = get_or_create_admin_client(&state, &cluster_id).await?;

    let topic_info = admin.get_topic_info(&name)?;

    Ok(serde_json::json!({
        "name": topic_info.name,
        "partitions": topic_info
            .partitions
            .into_iter()
            .map(|p| serde_json::json!({
                "id": p.id,
                "leader": p.leader,
                "replicas": p.replicas,
                "isr": p.isr,
            }))
            .collect::<Vec<_>>(),
    }))
}

async fn handle_topic_create(state: AppState, body: Value) -> Result<Value> {
    let cluster_id = get_string_param(&body, "cluster_id")?;
    let name = get_string_param(&body, "name")?;
    let num_partitions = get_optional_i32_param(&body, "num_partitions").unwrap_or(1);
    let replication_factor = get_optional_i32_param(&body, "replication_factor").unwrap_or(1);
    let config = get_hashmap_param(&body, "config");

    let admin = get_or_create_admin_client(&state, &cluster_id).await?;

    admin
        .create_topic(&name, num_partitions, replication_factor, config)
        .await?;

    Ok(serde_json::json!({ "name": name }))
}

async fn handle_topic_delete(state: AppState, body: Value) -> Result<Value> {
    let cluster_id = get_string_param(&body, "cluster_id")?;
    // 支持 topic 或 name 参数（前端使用 topic）
    let name = get_string_param(&body, "topic")
        .or_else(|_| get_string_param(&body, "name"))?;

    let admin = get_or_create_admin_client(&state, &cluster_id).await?;

    admin.delete_topic(&name).await?;

    // 清理 SQLite 中该 topic 的所有关联数据
    let _ = TopicStore::delete(state.db.inner(), &cluster_id, &name).await;
    let _ = delete_history_by_topic(&state.db, &cluster_id, &name).await;
    let _ = delete_favorite_by_topic(&state.db, &cluster_id, &name).await;
    let _ = delete_sent_messages_by_topic(&state.db, &cluster_id, &name).await;

    Ok(serde_json::json!({ "success": true }))
}

async fn handle_topic_batch_create(state: AppState, body: Value) -> Result<Value> {
    let cluster_id = get_string_param(&body, "cluster_id")?;
    let topics = body
        .get("topics")
        .and_then(|v| v.as_array())
        .ok_or_else(|| AppError::BadRequest("Missing topics array".to_string()))?;
    let continue_on_error = get_optional_bool_param(&body, "continue_on_error").unwrap_or(false);

    let admin = get_or_create_admin_client(&state, &cluster_id).await?;

    let mut created = Vec::with_capacity(topics.len());
    let mut failed = Vec::with_capacity(topics.len());

    for topic_req in topics {
        let name = topic_req
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        let num_partitions = topic_req
            .get("num_partitions")
            .and_then(|v| v.as_i64())
            .map(|v| v as i32)
            .unwrap_or(1);
        let replication_factor = topic_req
            .get("replication_factor")
            .and_then(|v| v.as_i64())
            .map(|v| v as i32)
            .unwrap_or(1);
        let config = topic_req
            .get("config")
            .and_then(|v| v.as_object())
            .map(|obj| {
                obj.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                    .collect()
            })
            .unwrap_or_default();

        match admin
            .create_topic(&name, num_partitions, replication_factor, config)
            .await
        {
            Ok(_) => created.push(name),
            Err(e) => {
                failed.push(serde_json::json!({
                    "name": name,
                    "error": e.to_string()
                }));
                if !continue_on_error {
                    return Ok(serde_json::json!({
                        "success": false,
                        "created": created,
                        "failed": failed
                    }));
                }
            }
        }
    }

    Ok(serde_json::json!({
        "success": failed.is_empty(),
        "created": created,
        "failed": failed
    }))
}

async fn handle_topic_batch_delete(state: AppState, body: Value) -> Result<Value> {
    let cluster_id = get_string_param(&body, "cluster_id")?;
    let topics = get_string_array_param(&body, "topics");
    let continue_on_error = get_optional_bool_param(&body, "continue_on_error").unwrap_or(false);

    let admin = get_or_create_admin_client(&state, &cluster_id).await?;

    let mut deleted = Vec::with_capacity(topics.len());
    let mut failed = Vec::with_capacity(topics.len());

    for topic_name in topics {
        match admin.delete_topic(&topic_name).await {
            Ok(_) => {
                // 清理 SQLite 中该 topic 的所有关联数据
                let _ = TopicStore::delete(state.db.inner(), &cluster_id, &topic_name).await;
                let _ = delete_history_by_topic(&state.db, &cluster_id, &topic_name).await;
                let _ = delete_favorite_by_topic(&state.db, &cluster_id, &topic_name).await;
                let _ = delete_sent_messages_by_topic(&state.db, &cluster_id, &topic_name).await;
                deleted.push(topic_name);
            }
            Err(e) => {
                failed.push(serde_json::json!({
                    "name": topic_name,
                    "error": e.to_string()
                }));
                if !continue_on_error {
                    return Ok(serde_json::json!({
                        "success": false,
                        "deleted": deleted,
                        "failed": failed
                    }));
                }
            }
        }
    }

    Ok(serde_json::json!({
        "success": failed.is_empty(),
        "deleted": deleted,
        "failed": failed
    }))
}

/// 删除集群下所有 topic（仅删除数据库元数据）
async fn handle_topic_delete_all(state: AppState, body: Value) -> Result<Value> {
    use crate::db::topic::TopicStore;

    let cluster_id = get_string_param(&body, "cluster_id")?;

    // 从数据库获取该集群下的所有 topic
    let topics = TopicStore::list_by_cluster(state.db.inner(), &cluster_id).await?;
    let topic_names: Vec<String> = topics.iter().map(|t| t.topic_name.clone()).collect();

    if topic_names.is_empty() {
        return Ok(serde_json::json!({
            "success": true,
            "deleted": Vec::<String>::new(),
            "failed": Vec::<serde_json::Value>::new(),
            "total_deleted": 0,
            "total_failed": 0
        }));
    }

    // 从数据库删除所有 topic 元数据及关联数据
    for topic_name in &topic_names {
        let _ = TopicStore::delete(state.db.inner(), &cluster_id, topic_name).await;
        let _ = delete_history_by_topic(&state.db, &cluster_id, topic_name).await;
        let _ = delete_favorite_by_topic(&state.db, &cluster_id, topic_name).await;
        let _ = delete_sent_messages_by_topic(&state.db, &cluster_id, topic_name).await;
    }

    Ok(serde_json::json!({
        "success": true,
        "deleted": topic_names,
        "failed": Vec::<serde_json::Value>::new(),
        "total_deleted": topic_names.len(),
        "total_failed": 0
    }))
}

async fn handle_topic_offsets(state: AppState, body: Value) -> Result<Value> {
    let cluster_id = get_string_param(&body, "cluster_id")?;
    let name = get_string_param(&body, "name")?;

    let clients = state.get_clients();
    let config = clients
        .get_config(&cluster_id)
        .ok_or_else(|| AppError::NotConnected(format!("Cluster '{}' is not connected", cluster_id)))?;

    let offset_manager = KafkaOffsetManager::new(&config);
    let partition_offsets = offset_manager.get_topic_partition_offsets(&config, &name)?;

    let details: Vec<Value> = partition_offsets
        .into_iter()
        .map(|p| {
            serde_json::json!({
                "topic": p.topic,
                "partition": p.partition,
                "leader": p.leader,
                "replicas": p.replicas,
                "isr": p.isr,
                "earliest_offset": p.earliest_offset,
                "latest_offset": p.latest_offset,
                "first_commit_time": p.first_commit_time,
                "last_commit_time": p.last_commit_time,
            })
        })
        .collect();

    Ok(serde_json::json!({ "offsets": details }))
}

/// 获取分区的 watermarks（low 和 high offset）
async fn handle_topic_partition_watermarks(state: AppState, body: Value) -> Result<Value> {
    let cluster_id = get_string_param(&body, "cluster_id")?;
    let topic = get_string_param(&body, "topic")?;
    let partition = get_i32_param(&body, "partition")?;

    let clients = state.get_clients();
    let config = clients.get_config(&cluster_id)
        .ok_or_else(|| AppError::NotConnected(format!("Cluster '{}' is not connected", cluster_id)))?;
    let admin = clients
        .get_admin(&cluster_id)
        .ok_or_else(|| AppError::NotConnected(format!("Cluster '{}' is not connected", cluster_id)))?;

    let watermarks = admin.get_partition_watermarks(&topic, partition, &config.brokers)?;

    Ok(serde_json::json!({
        "low_offset": watermarks.0,
        "high_offset": watermarks.1,
    }))
}

async fn handle_topic_config_get(state: AppState, body: Value) -> Result<Value> {
    let cluster_id = get_string_param(&body, "cluster_id")?;
    let name = get_string_param(&body, "name")?;

    let clients = state.get_clients();
    let admin = clients
        .get_admin(&cluster_id)
        .ok_or_else(|| AppError::NotConnected(format!("Cluster '{}' is not connected", cluster_id)))?;

    let config = admin.get_topic_config(&name).await?;

    Ok(serde_json::json!(config))
}

async fn handle_topic_config_alter(state: AppState, body: Value) -> Result<Value> {
    let cluster_id = get_string_param(&body, "cluster_id")?;
    let name = get_string_param(&body, "name")?;
    let config = get_hashmap_param(&body, "config");

    let clients = state.get_clients();
    let admin = clients
        .get_admin(&cluster_id)
        .ok_or_else(|| AppError::NotConnected(format!("Cluster '{}' is not connected", cluster_id)))?;

    admin.alter_topic_config(&name, config).await?;

    Ok(serde_json::json!({ "success": true }))
}

async fn handle_topic_partitions_add(state: AppState, body: Value) -> Result<Value> {
    let cluster_id = get_string_param(&body, "cluster_id")?;
    let name = get_string_param(&body, "name")?;
    let new_partitions = get_i32_param(&body, "new_partitions")?;

    let clients = state.get_clients();
    let admin = clients
        .get_admin(&cluster_id)
        .ok_or_else(|| AppError::NotConnected(format!("Cluster '{}' is not connected", cluster_id)))?;

    admin.create_partitions(&name, new_partitions).await?;

    Ok(serde_json::json!({ "success": true }))
}

async fn handle_topic_throughput(state: AppState, body: Value) -> Result<Value> {
    let cluster_id = get_string_param(&body, "cluster_id")?;
    let name = get_string_param(&body, "name")?;

    let clients = state.get_clients();
    let config = clients
        .get_config(&cluster_id)
        .ok_or_else(|| AppError::NotConnected(format!("Cluster '{}' is not connected", cluster_id)))?;

    let calculator = KafkaThroughputCalculator::new(&config);
    let throughput = calculator.calculate_topic_throughput(&config, &name)?;

    Ok(serde_json::json!({
        "topic": throughput.topic,
        "produce_throughput": {
            "messages_per_second": throughput.produce_throughput.messages_per_second,
            "bytes_per_second": throughput.produce_throughput.bytes_per_second,
            "window_seconds": throughput.produce_throughput.window_seconds,
        },
        "total_messages": throughput.total_messages,
        "partitions": throughput.partitions.iter().map(|p| serde_json::json!({
            "partition": p.partition,
            "earliest_offset": p.earliest_offset,
            "latest_offset": p.latest_offset,
            "message_count": p.message_count,
            "produce_rate": p.produce_rate,
            "first_message_time": p.first_message_time,
            "last_message_time": p.last_message_time,
        })).collect::<Vec<_>>(),
    }))
}

/// 查询当前正在刷新的集群列表
async fn handle_refresh_status(state: AppState) -> Result<Value> {
    let refresh_state = state.refresh_state.lock().expect("refresh state poisoned");
    let clusters: Vec<String> = refresh_state.refreshing_clusters.iter().cloned().collect();
    Ok(serde_json::json!({
        "refreshing_clusters": clusters
    }))
}

async fn handle_topic_refresh(state: AppState, body: Value) -> Result<Value> {
    // cluster_id 是可选参数，未指定时刷新所有集群
    let cluster_id = body.get("cluster_id").and_then(|v| v.as_str()).map(String::from);
    let topic_name = body.get("topic_name").and_then(|v| v.as_str()).map(String::from);

    // 如果有导入导出正在进行，跳过刷新
    {
        let lock = state.import_export_lock.lock().expect("import_export_lock poisoned");
        if lock.is_busy {
            return Ok(serde_json::json!({
                "success": true,
                "message": "Import/export in progress, skipping refresh",
            }));
        }
    }

    // 检查并设置刷新状态
    {
        let refresh_state = state.refresh_state.lock().expect("refresh state poisoned");
        if let Some(ref cluster) = cluster_id {
            if refresh_state.refreshing_clusters.contains(cluster) {
                return Err(AppError::BadRequest(format!(
                    "Cluster '{}' is already being refreshed, please wait",
                    cluster
                )));
            }
        }
    }

    // 立即返回成功，后台异步同步
    // 这样不会阻塞后续的 topic.list 请求
    let is_single_topic = topic_name.is_some();
    tokio::spawn(async move {
        if let (Some(cluster_id), Some(topic_name)) = (&cluster_id, &topic_name) {
            // 刷新指定集群中的单个 topic
            refresh_single_topic(state, cluster_id.clone(), topic_name.clone()).await;
        } else if let Some(cluster_id) = cluster_id {
            // 刷新指定集群
            refresh_single_cluster(state, cluster_id).await;
        } else {
            // 刷新所有集群
            refresh_all_clusters(state).await;
        }
    });

    // 立即返回成功
    let message = if is_single_topic {
        "Single topic refresh started in background"
    } else {
        "Topic refresh started in background"
    };
    Ok(serde_json::json!({
        "success": true,
        "message": message,
    }))
}

/// 刷新单个集群中指定 Topic（只拉取该 topic 的元数据，不遍历全部 topic）
pub async fn refresh_single_topic(state: AppState, cluster_id: String, topic_name: String) {
    use crate::db::cluster::ClusterStore;
    use crate::db::topic::TopicStore;

    // 标记为正在刷新
    {
        let mut refresh_state = state.refresh_state.lock().expect("refresh state poisoned");
        refresh_state.refreshing_clusters.insert(cluster_id.clone());
    }

    let _guard = RefreshGuard {
        cluster_id: cluster_id.clone(),
        refresh_state: state.refresh_state.clone(),
    };

    let cluster = match ClusterStore::get_by_name(state.db.inner(), &cluster_id).await {
        Ok(Some(cluster)) => cluster,
        Ok(None) => {
            tracing::error!("Cluster '{}' not found in database", cluster_id);
            return;
        }
        Err(e) => {
            tracing::error!("Failed to get cluster config: {}", e);
            return;
        }
    };

    let config = crate::config::KafkaConfig {
        brokers: cluster.brokers,
        request_timeout_ms: cluster.request_timeout_ms as u32,
        operation_timeout_ms: cluster.operation_timeout_ms as u32,
    };

    let clients = state.get_clients();
    let clients = if clients.get_admin(&cluster_id).is_some() {
        match clients.reconnect_cluster(&cluster_id, &config) {
            Ok(new_clients) => {
                state.set_clients(new_clients.clone());
                new_clients
            }
            Err(e) => {
                tracing::error!("Failed to reconnect cluster '{}': {}", cluster_id, e);
                return;
            }
        }
    } else {
        match clients.with_added_cluster(&cluster_id, &config) {
            Ok(new_clients) => {
                state.set_clients(new_clients.clone());
                new_clients
            }
            Err(e) => {
                tracing::error!("Failed to add cluster '{}': {}", cluster_id, e);
                return;
            }
        }
    };

    let admin = match clients.get_admin(&cluster_id) {
        Some(admin) => admin,
        None => {
            tracing::error!("Failed to get admin client for cluster '{}'", cluster_id);
            return;
        }
    };

    let _ = state.pools.reconnect(&cluster_id, &config, &state.config.pool).await;

    // 只拉取指定 topic 的元数据（fetch_metadata(Some(topic_name)) 不会遍历全部 topic）
    let topic_info = {
        let admin = admin.clone();
        let topic_for_closure = topic_name.clone();
        match tokio::task::spawn_blocking(move || admin.get_topic_info(&topic_for_closure)).await {
            Ok(Ok(info)) => Some(info),
            Ok(Err(e)) => {
                tracing::warn!("Topic '{}' not found in Kafka cluster '{}': {}", topic_name, cluster_id, e);
                None
            }
            Err(e) => {
                tracing::error!("Task join error: {}", e);
                return;
            }
        }
    };

    if let Some(info) = topic_info {
        let db = state.db.clone();
        let partition_count = info.partitions.len() as i32;
        let empty_config = std::collections::HashMap::with_capacity(0);
        if let Err(e) = TopicStore::upsert(db.inner(), &cluster_id, &topic_name, partition_count, 1, &empty_config).await {
            tracing::error!("Failed to upsert topic '{}': {}", topic_name, e);
        } else {
            tracing::info!("Refreshed single topic '{}' in cluster '{}': {} partitions", topic_name, cluster_id, partition_count);
        }
    } else {
        // topic 在 Kafka 中不存在，从数据库中删除
        match TopicStore::delete(state.db.inner(), &cluster_id, &topic_name).await {
            Ok(_) => {
                tracing::info!("Removed non-existent topic '{}' from database for cluster '{}'", topic_name, cluster_id);
            }
            Err(e) => {
                tracing::error!("Failed to delete topic '{}': {}", topic_name, e);
            }
        }
    }

    // 替换 rdkafka 内部缓存
    admin.clear_metadata_cache();
}

/// 刷新单个集群的 Topic 列表
pub async fn refresh_single_cluster(state: AppState, cluster_id: String) {
    use crate::db::cluster::ClusterStore;
    use crate::db::topic::TopicStore;

    tracing::info!("[refresh] Starting refresh for cluster '{}'", cluster_id);

    // 标记为正在刷新
    {
        let mut refresh_state = state.refresh_state.lock().expect("refresh state poisoned");
        refresh_state.refreshing_clusters.insert(cluster_id.clone());
    }

    // 确保退出时清除标记
    let _guard = RefreshGuard {
        cluster_id: cluster_id.clone(),
        refresh_state: state.refresh_state.clone(),
    };

    // 从数据库获取集群配置
    let cluster = match ClusterStore::get_by_name(state.db.inner(), &cluster_id).await {
        Ok(Some(cluster)) => cluster,
        Ok(None) => {
            tracing::error!("Cluster '{}' not found in database", cluster_id);
            return;
        }
        Err(e) => {
            tracing::error!("Failed to get cluster config: {}", e);
            return;
        }
    };

    let config = crate::config::KafkaConfig {
        brokers: cluster.brokers,
        request_timeout_ms: cluster.request_timeout_ms as u32,
        operation_timeout_ms: cluster.operation_timeout_ms as u32,
    };

    // 重连集群（创建新的客户端连接）
    let clients = state.get_clients();
    tracing::info!("[refresh] Reconnecting/adding cluster '{}' (admin exists: {})", cluster_id, clients.get_admin(&cluster_id).is_some());
    let clients = if clients.get_admin(&cluster_id).is_some() {
        // 已存在则重连
        match clients.reconnect_cluster(&cluster_id, &config) {
            Ok(new_clients) => {
                state.set_clients(new_clients.clone());
                new_clients
            }
            Err(e) => {
                tracing::error!("Failed to reconnect cluster '{}': {}", cluster_id, e);
                return;
            }
        }
    } else {
        // 不存在则添加
        match clients.with_added_cluster(&cluster_id, &config) {
            Ok(new_clients) => {
                state.set_clients(new_clients.clone());
                new_clients
            }
            Err(e) => {
                tracing::error!("Failed to add cluster '{}': {}", cluster_id, e);
                return;
            }
        }
    };

    let admin = match clients.get_admin(&cluster_id) {
        Some(admin) => admin,
        None => {
            tracing::error!("Failed to get admin client for cluster '{}'", cluster_id);
            return;
        }
    };

    // 同时重连连接池
    let _ = state.pools.reconnect(&cluster_id, &config, &state.config.pool).await;

    // 一次性获取所有 topic 名称 + 分区信息（只调用一次 fetch_metadata）
    tracing::info!("[refresh] Fetching metadata for cluster '{}' (timeout: {}ms)", cluster_id, config.operation_timeout_ms);
    let topics_with_partitions = {
        let admin = admin.clone();
        match tokio::task::spawn_blocking(move || admin.list_topics_with_partitions()).await {
            Ok(Ok(topics)) => {
                tracing::info!("[refresh] Fetched {} topics from Kafka for cluster '{}'", topics.len(), cluster_id);
                topics
            }
            Ok(Err(e)) => {
                tracing::error!("[refresh] Failed to fetch metadata from Kafka for cluster '{}': {} (timeout: {}ms)", cluster_id, e, config.operation_timeout_ms);
                return;
            }
            Err(e) => {
                tracing::error!("[refresh] Task join error for cluster '{}': {}", cluster_id, e);
                return;
            }
        }
    };

    let current_topics: Vec<String> = topics_with_partitions.iter()
        .map(|(name, _)| name.clone())
        .collect();

    // Sync to database (batch SQL optimization)
    match TopicStore::sync_topics(state.db.inner(), &cluster_id, &current_topics).await {
        Ok(sync_result) => {
            tracing::info!("[refresh] Synced topics for cluster '{}': +{} -{} (total in DB: {})", cluster_id, sync_result.added.len(), sync_result.removed.len(), current_topics.len());

            // 直接使用第一次 fetch 的结果，不需要二次 Kafka 查询
            let details: Vec<(String, i32)> = topics_with_partitions
                .into_iter()
                .map(|(name, n)| (name, n as i32))
                .collect();

            if let Err(e) = TopicStore::batch_upsert_details(state.db.inner(), &cluster_id, &details).await {
                tracing::error!("Failed to batch upsert topic details: {}", e);
            }
        }
        Err(e) => {
            tracing::error!("Failed to sync topics: {}", e);
        }
    }

    // 替换 rdkafka 内部缓存：用单 topic metadata 替换 70k topic 的全量缓存
    admin.clear_metadata_cache();
    tracing::info!("[refresh] Completed refresh for cluster '{}'", cluster_id);
}

/// 刷新所有集群的 Topic 列表（在单个任务中，各集群并行刷新）
async fn refresh_all_clusters(state: AppState) {
    use crate::db::cluster::ClusterStore;

    // 获取所有集群
    let clusters = match ClusterStore::list(state.db.inner(), None, None).await {
        Ok(clusters) => clusters,
        Err(e) => {
            tracing::error!("Failed to list clusters: {}", e);
            return;
        }
    };

    tracing::info!("Refreshing all {} clusters in parallel", clusters.len());

    // 并行刷新所有集群
    let mut tasks = Vec::with_capacity(clusters.len());
    for cluster in clusters {
        let state = state.clone();
        let cluster_id = cluster.name;
        tasks.push(tokio::spawn(async move {
            refresh_single_cluster(state, cluster_id).await;
        }));
    }

    // 等待所有任务完成
    for task in tasks {
        let _ = task.await;
    }

    tracing::info!("Completed refreshed all clusters");
}

async fn handle_topic_search(state: AppState, body: Value) -> Result<Value> {
    use crate::db::topic::TopicStore;

    // 获取搜索关键词（可选参数）
    let keyword = body.get("keyword").and_then(|v| v.as_str()).filter(|s| !s.is_empty());

    let start = std::time::Instant::now();
    tracing::info!("[search] keyword: {:?}", keyword);

    let topics = if let Some(kw) = keyword {
        // 有搜索关键词时，使用模糊查询
        TopicStore::search_topics(state.db.inner(), kw).await?
    } else {
        // 无关键词时，返回所有 topic（限制 100 条）
        TopicStore::list_all_limit(state.db.inner(), 100).await?
    };

    tracing::info!("[search] found {} topics in {:?}", topics.len(), start.elapsed());

    // 转换为响应格式
    let results: Vec<Value> = topics
        .into_iter()
        .map(|topic| {
            serde_json::json!({
                "cluster": topic.cluster_id,
                "topic": topic.topic_name,
            })
        })
        .collect();

    Ok(serde_json::json!({ "results": results }))
}

async fn handle_topic_count(state: AppState, body: Value) -> Result<Value> {
    let cluster_id = get_string_param(&body, "cluster_id")?;

    let topics = TopicStore::list_by_cluster(state.db.inner(), &cluster_id).await?;

    Ok(serde_json::json!({ "count": topics.len() }))
}

async fn handle_topic_cleanup_orphans(state: AppState, _body: Value) -> Result<Value> {
    use crate::db::cluster::ClusterStore;
    use crate::db::topic::TopicStore;

    // 获取所有有效的集群 ID
    let clusters = ClusterStore::list(state.db.inner(), None, None).await?;
    let valid_cluster_ids: Vec<String> = clusters.into_iter().map(|c| c.name).collect();

    // 清理孤儿 Topic
    let removed = TopicStore::cleanup_orphan_topics(state.db.inner(), &valid_cluster_ids).await?;

    Ok(serde_json::json!({
        "success": true,
        "removed": removed,
        "count": removed.len()
    }))
}

// ==================== Message ====================

async fn handle_message_list(state: AppState, body: Value) -> Result<Value> {
    let cluster_id = get_string_param(&body, "cluster_id")?;
    let topic = get_string_param(&body, "topic")?;
    let partition = get_optional_i32_param(&body, "partition");
    let offset = get_optional_i64_param(&body, "offset");
    let max_messages = get_optional_i64_param(&body, "max_messages").map(|v| v as usize);
    let limit = get_optional_i64_param(&body, "limit").map(|v| v as usize);
    let start_time = get_optional_i64_param(&body, "start_time");
    let end_time = get_optional_i64_param(&body, "end_time");
    let search = get_optional_string_param(&body, "search");
    let search_in = get_optional_string_param(&body, "search_in");
    let fetch_mode = get_optional_string_param(&body, "fetchMode");
    let sort = get_optional_string_param(&body, "sort");

    // 首先确保集群客户端已创建（如果未创建则自动创建）
    let config = ensure_cluster_client(&state, &cluster_id).await?;

    let max_msgs = limit.or(max_messages).unwrap_or(100);

    // 直接使用临时 consumer 获取消息（避免连接池状态问题）
    let messages = fetch_messages_with_temp_consumer(
        &config.brokers,
        &topic,
        partition,
        offset,
        max_msgs,
        start_time,
        end_time,
        search,
        search_in,
        fetch_mode.as_deref(),
        sort.as_deref(),
    )
    .await?;

    // 获取 Schema Registry 配置，用于消息解码
    let schema_info = {
        let pool = state.get_pool();
        let cfg = SchemaRegistryStore::get_config(&pool, &cluster_id).await.ok().flatten();
        let schema = if cfg.is_some() {
            SchemaStore::get_latest_schema(&pool, &cluster_id, &topic).await.ok().flatten()
        } else {
            None
        };
        cfg.zip(schema)
    };

    // 优化：预分配 Vec 容量，减少扩容开销
    let records: Vec<Value> = messages
        .into_iter()
        .map(|msg| {
            // 优化：避免不必要的 clone，直接使用 value
            let mut value = msg.value.unwrap_or_default();

            // 尝试使用 Schema 解码消息（与流式路径共用同一 helper）
            if let Some((ref _config, ref schema)) = schema_info {
                if let Some(decoded) = try_decode_schema_value(&schema.schema_type, &schema.schema_json, &value) {
                    value = decoded;
                }
            }

            serde_json::json!({
                "partition": msg.partition,
                "offset": msg.offset,
                "key": msg.key,
                "value": value,
                "timestamp": msg.timestamp,
            })
        })
        .collect();

    Ok(serde_json::json!({ "messages": records }))
}

// ============================================================
// 消息查询引擎（流式 / 非流式 / 单条获取共用）
//
// 设计要点：
// 1. 默认单 consumer 手动 assign 所有分区；大批量浏览首屏后按 inclusive offset
//    分段，最多 10 个 consumer 并行（每个 consumer 仍 assign 所有分区的对应段）
// 2. enable.partition.eof=true：以 broker 的 PartitionEOF 作为分区读完的权威信号，
//    搜索/时间范围无匹配时秒级结束（原实现要靠 30s+ 饥饿等待兜底）
// 3. 输出策略：流式列表由前端排序，命中即输出；普通浏览按 Offset 游标分页。
//    非流式/导出保留 K 路归并，按 (timestamp, offset) 有序输出。
// 4. 引擎为同步阻塞实现，调用方必须用 spawn_blocking 包裹，
//    避免 consumer.poll 阻塞 tokio worker 线程（原实现直接跑在 worker 上）
// ============================================================

/// 列表内联 value 上限（128KB）：超出则截断并置 value_truncated 标记，
/// 前端通过 message.get 按需拉取完整内容
const MAX_INLINE_VALUE_BYTES: usize = 128 * 1024;
/// 流式推送：首批 100 条快速显示，后续每批 500 条降低 IPC 与前端排序频率。
/// 任意分区有消息即可凑批，不等待所有分区就绪。
const STREAM_INITIAL_BATCH_SIZE: usize = 100;
const STREAM_BATCH_SIZE: usize = 500;
/// 流式推送每批字节数上限：大 value 查询时按条数攒批内存不可控。
const STREAM_BATCH_BYTES: usize = 8 * 1024 * 1024;
/// 普通浏览：首屏每分区 20 条；首屏后一次规划各分区全部剩余范围。
/// <=200 使用一个 consumer 读取所有分区，>200 才把剩余范围切成多个 shard。
/// 页内仍按 100/500 流式推送。
const BROWSE_FIRST_PAGE_SIZE: usize = 20;
/// 每分区总上限超过 200 时，首屏后将剩余范围切成最多 10 个 inclusive offset 段，
/// 由多个 consumer 各读一段；不超过 200 时始终由单 consumer 一次读取剩余范围。
const BROWSE_PARALLEL_THRESHOLD: usize = 200;
const BROWSE_PARALLEL_CONSUMERS: usize = 10;
const BROWSE_CURSOR_VERSION: u8 = 1;
/// 查询总时长上限：留 5s 余量，确保在前端 90s 超时前完成收尾
const MAX_QUERY_TIME_SECS: u64 = 85;
/// 收到首条消息前的等待上限（必须超过 socket.timeout.ms=60s，慢 broker 的首个 Fetch 才有机会完成）
const FIRST_MESSAGE_TIMEOUT_SECS: u64 = 75;
/// 收到首条消息后的饥饿等待上限（正常路径由 EOF 结束，这里仅作 EOF 未触发的兜底）
const STARVATION_SECS: u64 = 30;
/// 关键词搜索默认每批最多读取 64MiB，防止大 value Topic 按条数扫描时失控。
const DEFAULT_SEARCH_SCAN_BYTES: u64 = 64 * 1024 * 1024;
/// 每批搜索的时间预算。全量搜索由前端携带游标自动续批，而不是单次请求无限扫描。
const DEFAULT_SEARCH_SCAN_DURATION_MS: u64 = 10_000;
const SEARCH_CURSOR_VERSION: u8 = 1;

#[derive(Clone, Debug)]
struct SearchOptions {
    /// 每分区每批的 offset 窗口宽度；与实际消息数可能不同（compact 后 offset 有空洞）。
    scan_batch_size: usize,
    /// 全分区合计原始消息扫描预算；未指定时按 scan_batch_size * 分区数计算。
    max_scan_messages: Option<usize>,
    max_scan_bytes: u64,
    max_scan_duration_ms: u64,
    /// 全分区合计匹配结果预算。
    max_results: Option<usize>,
    cursor: Option<MessageSearchCursor>,
}

impl SearchOptions {
    fn from_body(body: &Value, max_messages: usize) -> Result<Self> {
        let positive_usize = |key: &str| {
            get_optional_i64_param(body, key)
                .filter(|v| *v > 0)
                .map(|v| (v as usize).min(100_000))
        };
        let cursor = body
            .get("search_cursor")
            .filter(|v| !v.is_null())
            .map(|v| serde_json::from_value::<MessageSearchCursor>(v.clone()))
            .transpose()
            .map_err(|e| AppError::BadRequest(format!("Invalid search_cursor: {}", e)))?;
        Ok(Self {
            scan_batch_size: positive_usize("scan_batch_size")
                .unwrap_or(max_messages)
                .clamp(1, 100_000),
            max_scan_messages: positive_usize("max_scan_messages"),
            max_scan_bytes: get_optional_i64_param(body, "max_scan_bytes")
                .filter(|v| *v > 0)
                .map(|v| (v as u64).min(1024 * 1024 * 1024))
                .unwrap_or(DEFAULT_SEARCH_SCAN_BYTES),
            max_scan_duration_ms: get_optional_i64_param(body, "max_scan_duration_ms")
                .filter(|v| *v > 0)
                .map(|v| (v as u64).min(MAX_QUERY_TIME_SECS * 1000))
                .unwrap_or(DEFAULT_SEARCH_SCAN_DURATION_MS),
            max_results: positive_usize("max_results"),
            cursor,
        })
    }
}

fn browse_scan_newest(fetch_mode: &str, specific_offset: Option<i64>) -> bool {
    // 保留旧 API：显式 offset 始终从该位置向前读；只有普通 newest/oldest 使用方向游标。
    fetch_mode != "oldest" && specific_offset.is_none()
}

#[derive(Clone, Debug)]
struct BrowseOptions {
    /// 首页固定 20；首屏后统一为全部会话剩余额度，是否分段只由 200 阈值决定。
    page_size: usize,
    cursor: Option<MessageBrowseCursor>,
}

impl BrowseOptions {
    fn from_body(body: &Value, max_messages: usize) -> Result<Option<Self>> {
        if !body.get("browse_paged").and_then(Value::as_bool).unwrap_or(false) {
            return Ok(None);
        }
        let cursor = body
            .get("browse_cursor")
            .filter(|v| !v.is_null())
            .map(|v| serde_json::from_value::<MessageBrowseCursor>(v.clone()))
            .transpose()
            .map_err(|e| AppError::BadRequest(format!("Invalid browse_cursor: {}", e)))?;
        let continuation = cursor
            .as_ref()
            .is_some_and(|cursor| cursor.completed_pages > 0);
        let page_size = if continuation {
            // 所有续页都一次覆盖各分区 remaining；>200 时才在 watermark 规划后分段。
            max_messages
        } else {
            // 无论是否启用大批量并发，首屏和首屏重试始终为 20。
            BROWSE_FIRST_PAGE_SIZE
        };
        Ok(Some(Self { page_size, cursor }))
    }

    fn use_parallel_consumers(&self, max_messages: usize) -> bool {
        max_messages > BROWSE_PARALLEL_THRESHOLD
            && self
                .cursor
                .as_ref()
                .is_some_and(|cursor| cursor.completed_pages > 0)
    }

    fn total_target(&self, session_max_messages: usize, partition_count: usize) -> usize {
        if let Some(cursor) = self.cursor.as_ref() {
            cursor
                .partitions
                .values()
                .map(|state| {
                    if state.position.done {
                        0
                    } else {
                        self.page_size.min(state.remaining)
                    }
                })
                .sum()
        } else {
            self.page_size
                .min(session_max_messages)
                .saturating_mul(partition_count)
        }
    }
}

/// 可序列化续扫游标。固定 Topic、查询条件及 high-watermark 快照，避免续扫时新消息造成重复。
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct MessageSearchCursor {
    version: u8,
    topic: String,
    search: String,
    search_in: String,
    fetch_mode: String,
    start_time: Option<i64>,
    end_time: Option<i64>,
    partitions: HashMap<i32, PartitionSearchCursor>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct PartitionSearchCursor {
    /// 本次搜索的逻辑边界（均为 inclusive），不是当前批次窗口。
    start_offset: i64,
    end_offset: i64,
    /// 无活动窗口时：newest 为最高未扫描 offset，oldest 为最低未扫描 offset；
    /// 有活动窗口时：窗口内下一条待消费 offset。
    next_offset: i64,
    /// Kafka 只能向前消费。newest 模式部分窗口被预算中断后，需要保留窗口两端，
    /// 续扫窗口剩余部分，再跳到更早窗口，避免漏掉窗口尾部或重复整个 Topic。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    window_start: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    window_end: Option<i64>,
    #[serde(default)]
    done: bool,
    #[serde(default)]
    retention_truncated: bool,
}

impl PartitionSearchCursor {
    fn new(start_offset: i64, end_offset: i64, newest: bool) -> Self {
        let done = start_offset > end_offset;
        Self {
            start_offset,
            end_offset,
            next_offset: if newest { end_offset } else { start_offset },
            window_start: None,
            window_end: None,
            done,
            retention_truncated: false,
        }
    }
}

/// 普通浏览游标：max_messages 是整个会话的每分区总上限，不是单页大小。
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct MessageBrowseCursor {
    version: u8,
    topic: String,
    fetch_mode: String,
    start_time: Option<i64>,
    end_time: Option<i64>,
    specific_offset: Option<i64>,
    max_messages: usize,
    /// 已完成页数：0 表示首屏重试仍为 20；>=1 一次读取剩余范围，>200 时才并发分段。
    completed_pages: u32,
    /// 显式 offset 查询固定为正向扫描，不受展示用 newest 排序影响。
    scan_newest: bool,
    partitions: HashMap<i32, PartitionBrowseCursor>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct PartitionBrowseCursor {
    /// 首页快照：low inclusive、high exclusive；续页绝不扩大 high 以纳入新消息。
    low_watermark: i64,
    high_watermark: i64,
    /// 复用关键词搜索的 inclusive offset 窗口与半窗续扫算法。
    #[serde(flatten)]
    position: PartitionSearchCursor,
    /// 该分区在整个浏览会话中尚可返回的消息数。
    remaining: usize,
}

#[derive(Clone, Debug, serde::Serialize)]
struct SearchProgress {
    scanned_messages: usize,
    scanned_bytes: u64,
    matched_messages: usize,
    partitions_completed: usize,
    partitions_total: usize,
    /// 当前页仍在等待 Fetch/EOF 的分区；前端用于展示慢分区。
    waiting_partitions: Vec<i32>,
    elapsed_ms: u64,
}

#[derive(Clone, Debug, serde::Serialize)]
struct SearchQueryOutcome {
    complete: bool,
    has_more: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_cursor: Option<MessageSearchCursor>,
    scanned_messages: usize,
    scanned_bytes: u64,
    matched_messages: usize,
    /// 本批是否真正消费了消息或完成了至少一个 offset 窗口；用于区分“暂时无消息”和“游标未推进”。
    made_progress: bool,
    partitions_completed: usize,
    partitions_total: usize,
    stop_reason: &'static str,
    retention_truncated: bool,
    elapsed_ms: u64,
}

#[derive(Clone, Debug, serde::Serialize)]
struct BrowseQueryOutcome {
    /// 只有自然到达页边界才为 true；timeout/cancelled/client_closed 均不能提交游标。
    page_complete: bool,
    complete: bool,
    has_more: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_cursor: Option<MessageBrowseCursor>,
    made_progress: bool,
    partitions_completed: usize,
    partitions_total: usize,
    stop_reason: &'static str,
    retention_truncated: bool,
    elapsed_ms: u64,
}

struct QueryOutcome {
    sent: usize,
    search: Option<SearchQueryOutcome>,
    browse: Option<BrowseQueryOutcome>,
}

struct CalculatedOffsets {
    ranges: HashMap<i32, TimeRangeInfo>,
    search_partitions: HashMap<i32, PartitionSearchCursor>,
    browse_partitions: HashMap<i32, PartitionBrowseCursor>,
}

fn search_batch_made_progress(scanned_messages: usize, completed_windows: usize) -> bool {
    scanned_messages > 0 || completed_windows > 0
}

/// 查询类 consumer 的统一配置（流式/非流式/单条获取共用，避免多处复制导致配置漂移。
/// 原实现 max.partition.fetch.bytes 被设置两次，大批量分支的 50MB 总是被覆盖回 10MB）
///
/// 注意：查询路径必须保持手动 assign + 不提交 offset，禁止 subscribe / commit——
/// 手动 assign 不进组（无心跳/rebalance），不 commit 则不写 __consumer_offsets，
/// broker 上不会注册消费者组实体，查询结束断开即无残留。
fn build_query_consumer_config(brokers: &str, group_id: &str, large_fetch: bool) -> rdkafka::ClientConfig {
    let mut cfg = rdkafka::ClientConfig::new();
    cfg.set("bootstrap.servers", brokers)
        .set("group.id", group_id)
        .set("enable.auto.commit", "false")
        .set("auto.offset.reset", "earliest")
        // EOF 作为分区读完的权威信号
        .set("enable.partition.eof", "true")
        // 强制使用 IPv4，避免 IPv6 连接问题
        .set("broker.address.family", "v4")
        .set("socket.nagle.disable", "true")
        // 不显式设置 socket.receive.buffer.bytes：Linux 下显式 SO_RCVBUF 会关闭内核
        // autotune，固定 256KB 窗口把高延迟链路吞吐钉死在 256KB/RTT；交给 OS autotune
        // FetchRequest 超时 = socket.timeout.ms。慢 broker 响应可能超过 10s，放宽到 60s（librdkafka 默认值）
        .set("socket.timeout.ms", "60000")
        .set("connections.max.idle.ms", "540000")
        .set("reconnect.backoff.ms", "50")
        .set("reconnect.backoff.max.ms", "500")
        .set("socket.connection.setup.timeout.ms", "3000")
        // 不设置 metadata.max.age.ms（默认 5min）：临时 consumer 全新启动必然现取 metadata，
        // 过激的 5s 刷新只会在长查询中途往 fetch 流水线里插入额外 RTT
        // 允许大消息（必须 >= max.partition.fetch.bytes）
        .set("fetch.message.max.bytes", "52428800");
    if large_fetch {
        // 大批量（导出等）：大缓冲减少响应数，吞吐优先
        cfg.set("fetch.min.bytes", "65536")
            .set("fetch.wait.max.ms", "100")
            .set("fetch.max.bytes", "52428800")
            .set("max.partition.fetch.bytes", "52428800");
    } else {
        // 交互式查询 / message.get 单条拉取：首包延迟最小，受限链路上进度更平滑
        cfg.set("fetch.min.bytes", "1")
            .set("fetch.wait.max.ms", "50")
            .set("fetch.max.bytes", "10485760")
            .set("max.partition.fetch.bytes", "10485760");
    }
    cfg
}

/// 查询 consumer 的 context：statistics.interval.ms 触发的 stats 回调，输出每 broker 的
/// wire 字节/RTT/broker 限流时间——区分慢查询瓶颈（网络 vs broker quota vs broker 算力）
/// 的权威数据。计数器为 consumer 生命周期累计值，相邻两行求差即得该间隔速率。
#[derive(Debug)]
struct QueryConsumerContext;

impl rdkafka::ClientContext for QueryConsumerContext {
    fn stats(&self, stats: rdkafka::Statistics) {
        for b in stats.brokers.values() {
            // 跳过 bootstrap 伪节点与未建立连接的 broker
            if b.nodeid < 0 || b.state != "UP" {
                continue;
            }
            let rtt_us = b.rtt.as_ref().map_or(0, |w| w.avg);
            let throttle_us = b.throttle.as_ref().map_or(0, |w| w.max);
            let fetches = b.req.get("Fetch").copied().unwrap_or(0);
            tracing::info!(
                "[Query][stats] {} rxbytes={} rx_resp={} fetches={} rtt_avg={}us throttle_max={}us timeouts={} partial={}",
                b.name, b.rxbytes, b.rx, fetches, rtt_us, throttle_us, b.req_timeouts, b.rxpartial
            );
        }
    }
}

impl rdkafka::consumer::ConsumerContext for QueryConsumerContext {}

/// 查询引擎专用 consumer 类型（带 stats 回调）
type QueryConsumer = rdkafka::consumer::BaseConsumer<QueryConsumerContext>;

/// 不区分大小写的搜索词（ASCII 路径零分配；非 ASCII 回退到 Unicode 小写比较）
enum SearchTerm {
    Ascii(Vec<u8>),
    Unicode(String),
}

fn prepare_search_term(term: &str) -> SearchTerm {
    if term.is_ascii() {
        SearchTerm::Ascii(term.to_ascii_lowercase().into_bytes())
    } else {
        SearchTerm::Unicode(term.to_lowercase())
    }
}

fn bytes_contain_ci(haystack: &[u8], term: &SearchTerm) -> bool {
    match term {
        SearchTerm::Ascii(needle) => {
            !needle.is_empty()
                && haystack.len() >= needle.len()
                && haystack.windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle))
        }
        SearchTerm::Unicode(needle) => std::str::from_utf8(haystack)
            .map_or(false, |s| s.to_lowercase().contains(needle.as_str())),
    }
}

/// 检查消息是否匹配搜索条件（直接在原始字节上匹配，不做 UTF-8 转换和逐消息小写分配）
fn message_matches_search(
    key: Option<&[u8]>,
    value: Option<&[u8]>,
    term: &SearchTerm,
    search_in: Option<&str>,
) -> bool {
    match search_in.unwrap_or("all") {
        "key" => key.map_or(false, |k| bytes_contain_ci(k, term)),
        "value" => value.map_or(false, |v| bytes_contain_ci(v, term)),
        _ => {
            key.map_or(false, |k| bytes_contain_ci(k, term))
                || value.map_or(false, |v| bytes_contain_ci(v, term))
        }
    }
}

/// 转换 payload 为 String；超过 limit 时截断到 UTF-8 字符边界并返回 truncated=true
fn convert_payload(bytes: Option<&[u8]>, limit: Option<usize>) -> (Option<String>, bool) {
    let bytes = match bytes {
        Some(b) => b,
        None => return (None, false),
    };
    let s = match std::str::from_utf8(bytes) {
        Ok(s) => s,
        Err(_) => return (None, false),
    };
    if let Some(max) = limit {
        if s.len() > max {
            let mut end = max;
            while !s.is_char_boundary(end) {
                end -= 1;
            }
            return (Some(s[..end].to_string()), true);
        }
    }
    (Some(s.to_string()), false)
}

/// 按 Schema Registry 的 schema 解码消息 value（base64 文本 → Avro/Protobuf → JSON 字符串）
/// 流式/非流式列表路径与 message.get 共用；非 base64、解码失败、非 AVRO/PROTOBUF 均返回 None（保留原值）
fn try_decode_schema_value(schema_type: &str, schema_json: &str, value: &str) -> Option<String> {
    let decoded_bytes = base64::engine::general_purpose::STANDARD.decode(value).ok()?;
    let json_value = match schema_type {
        "AVRO" => AvroCodec::decode(schema_json, &decoded_bytes).ok()?,
        "PROTOBUF" => ProtobufCodec::decode_simple(schema_json, &decoded_bytes).ok()?,
        _ => return None,
    };
    serde_json::to_string(&json_value).ok()
}

/// 完成当前窗口并推进到逻辑范围内的下一段未扫描区域。
fn complete_search_window(cursor: &mut PartitionSearchCursor, newest: bool) {
    let (Some(window_start), Some(window_end)) = (cursor.window_start, cursor.window_end) else {
        return;
    };
    cursor.next_offset = if newest {
        window_start.saturating_sub(1)
    } else {
        window_end.saturating_add(1)
    };
    cursor.done = if newest {
        window_start <= cursor.start_offset
    } else {
        window_end >= cursor.end_offset
    };
    cursor.window_start = None;
    cursor.window_end = None;
}

/// 为分区规划本批窗口；返回 None 表示该分区的逻辑范围已全部扫描。
fn plan_search_window(
    cursor: &mut PartitionSearchCursor,
    batch_size: usize,
    newest: bool,
) -> Option<(i64, i64)> {
    if cursor.done {
        return None;
    }
    if let (Some(window_start), Some(window_end)) = (cursor.window_start, cursor.window_end) {
        if cursor.next_offset <= window_end && window_start <= window_end {
            return Some((cursor.next_offset.max(window_start), window_end));
        }
        complete_search_window(cursor, newest);
    }
    if cursor.done {
        return None;
    }

    let width = i64::try_from(batch_size.max(1)).unwrap_or(i64::MAX);
    let (start, end) = if newest {
        let end = cursor.next_offset.min(cursor.end_offset);
        if end < cursor.start_offset {
            cursor.done = true;
            return None;
        }
        (
            end.saturating_sub(width.saturating_sub(1))
                .max(cursor.start_offset),
            end,
        )
    } else {
        let start = cursor.next_offset.max(cursor.start_offset);
        if start > cursor.end_offset {
            cursor.done = true;
            return None;
        }
        (
            start,
            start.saturating_add(width - 1).min(cursor.end_offset),
        )
    };
    cursor.window_start = Some(start);
    cursor.window_end = Some(end);
    cursor.next_offset = start;
    Some((start, end))
}

/// 完成当前浏览窗口并推进游标；不在同一个 consumer 内继续 seek。
/// 未扫描范围由下一次请求的新 consumer 读取，保持每个 consumer 只定位一次。
fn complete_browse_window(state: &mut PartitionBrowseCursor, scan_newest: bool) {
    complete_search_window(&mut state.position, scan_newest);
    if state.remaining == 0 {
        // 总预算在窗口尾恰好耗尽时，不能被窗口推进逻辑重新打开。
        state.position.done = true;
    }
}

/// 续扫时应用最新 watermark。未扫描部分若已被 retention/truncation 删除，跳过并显式上报，
/// 绝不能依赖 auto.offset.reset 静默重读或漏读。
fn apply_cursor_watermarks(cursor: &mut PartitionSearchCursor, low: i64, high: i64, newest: bool) {
    if cursor.done {
        return;
    }
    let current_end = high.saturating_sub(1);
    if low > cursor.start_offset {
        cursor.start_offset = low;
        cursor.retention_truncated = true;
    }
    if current_end < cursor.end_offset {
        cursor.end_offset = current_end;
        cursor.retention_truncated = true;
    }
    if cursor.start_offset > cursor.end_offset {
        cursor.done = true;
        cursor.window_start = None;
        cursor.window_end = None;
        return;
    }

    if let (Some(window_start), Some(window_end)) = (cursor.window_start, cursor.window_end) {
        cursor.next_offset = cursor.next_offset.max(low);
        let clamped_window_end = window_end.min(cursor.end_offset);
        cursor.window_end = Some(clamped_window_end);
        if cursor.next_offset > clamped_window_end || window_start > clamped_window_end {
            complete_search_window(cursor, newest);
        }
    }

    if cursor.window_start.is_none() && !cursor.done {
        if newest {
            cursor.next_offset = cursor.next_offset.min(cursor.end_offset);
            if cursor.next_offset < cursor.start_offset {
                cursor.done = true;
            }
        } else {
            cursor.next_offset = cursor.next_offset.max(cursor.start_offset);
            if cursor.next_offset > cursor.end_offset {
                cursor.done = true;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn validate_search_cursor(
    cursor: &MessageSearchCursor,
    topic: &str,
    search: &str,
    search_in: &str,
    fetch_mode: &str,
    start_time: Option<i64>,
    end_time: Option<i64>,
    partitions: &[i32],
) -> Result<()> {
    let valid = cursor.version == SEARCH_CURSOR_VERSION
        && cursor.topic == topic
        && cursor.search == search
        && cursor.search_in == search_in
        && cursor.fetch_mode == fetch_mode
        && cursor.start_time == start_time
        && cursor.end_time == end_time
        && cursor.partitions.len() == partitions.len()
        && partitions.iter().all(|p| cursor.partitions.contains_key(p));
    if !valid {
        return Err(AppError::BadRequest(
            "search_cursor does not match the topic, query conditions, or partitions".to_string(),
        ));
    }
    for state in cursor.partitions.values() {
        if state.window_start.is_some() != state.window_end.is_some() {
            return Err(AppError::BadRequest(
                "Invalid search_cursor window".to_string(),
            ));
        }
        if let (Some(start), Some(end)) = (state.window_start, state.window_end) {
            if start > end || state.next_offset < start || state.next_offset > end.saturating_add(1)
            {
                return Err(AppError::BadRequest(
                    "Invalid search_cursor position".to_string(),
                ));
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn validate_browse_cursor(
    cursor: &MessageBrowseCursor,
    topic: &str,
    fetch_mode: &str,
    start_time: Option<i64>,
    end_time: Option<i64>,
    specific_offset: Option<i64>,
    max_messages: usize,
    partitions: &[i32],
) -> Result<()> {
    let valid = cursor.version == BROWSE_CURSOR_VERSION
        && cursor.topic == topic
        && cursor.fetch_mode == fetch_mode
        && cursor.start_time == start_time
        && cursor.end_time == end_time
        && cursor.specific_offset == specific_offset
        && cursor.max_messages == max_messages
        && cursor.scan_newest == browse_scan_newest(fetch_mode, specific_offset)
        && cursor.partitions.len() == partitions.len()
        && partitions.iter().all(|p| cursor.partitions.contains_key(p));
    if !valid {
        return Err(AppError::BadRequest(
            "browse_cursor does not match the topic, query conditions, total limit, or partitions"
                .to_string(),
        ));
    }
    for state in cursor.partitions.values() {
        if state.high_watermark < state.low_watermark
            || state.remaining > max_messages
            || (state.remaining == 0 && !state.position.done)
            || state.position.start_offset < state.low_watermark
            || state.position.end_offset >= state.high_watermark
        {
            return Err(AppError::BadRequest("Invalid browse_cursor state".to_string()));
        }
        let position = &state.position;
        if position.window_start.is_some() != position.window_end.is_some() {
            return Err(AppError::BadRequest("Invalid browse_cursor window".to_string()));
        }
        if let (Some(start), Some(end)) = (position.window_start, position.window_end) {
            if start > end || position.next_offset < start || position.next_offset > end.saturating_add(1)
            {
                return Err(AppError::BadRequest("Invalid browse_cursor position".to_string()));
            }
        }
    }
    Ok(())
}

/// 批量计算所有分区的读取范围（start/end offset 均 inclusive）
/// offsets_for_times 一次 RPC 覆盖全部分区（原实现每分区各 2 次 RPC）
#[allow(clippy::too_many_arguments)]
fn calculate_offsets_batch(
    consumer: &QueryConsumer,
    topic: &str,
    partitions: &[i32],
    max_messages: usize,
    specific_offset: Option<i64>,
    start_time: Option<i64>,
    end_time: Option<i64>,
    fetch_mode: Option<&str>,
    search: Option<(&SearchOptions, &MessageSearchCursor)>,
    browse: Option<(&BrowseOptions, &MessageBrowseCursor)>,
) -> Result<CalculatedOffsets> {
    use rdkafka::consumer::Consumer;
    use rdkafka::TopicPartitionList;
    use std::time::Duration;

    let empty_range = |low: i64, high: i64| TimeRangeInfo {
        start_offset: low,
        end_offset: low - 1,
        low_watermark: low,
        high_watermark: high,
    };
    let search_resume = search.is_some_and(|(_, cursor)| !cursor.partitions.is_empty());
    let browse_resume = browse.is_some_and(|(_, cursor)| !cursor.partitions.is_empty());
    let has_resume_cursor = search_resume || browse_resume;
    let newest = fetch_mode != Some("oldest");

    // watermarks：批量 ListOffsets RPC 覆盖全部分区。
    let watermarks = fetch_watermarks_batch(consumer, topic, partitions)?;

    // 续扫游标已固定时间范围对应的 offset，无需再次 offsets_for_times。
    let query_offsets_for_time = |ts: i64| -> HashMap<i32, i64> {
        let mut tpl = TopicPartitionList::new();
        let mut has_valid = false;
        for &p in partitions {
            let (low, high) = watermarks[&p];
            if low < high {
                tpl.add_partition_offset(topic, p, rdkafka::Offset::Offset(ts))
                    .ok();
                has_valid = true;
            }
        }
        let mut map = HashMap::new();
        if !has_valid {
            return map;
        }
        for attempt in 1..=2 {
            match consumer.offsets_for_times(tpl.clone(), Duration::from_secs(30)) {
                Ok(r) => {
                    for elem in r.elements_for_topic(topic) {
                        // 错误分区回退 watermark，保守多查但不静默丢数据。
                        if elem.error().is_err() {
                            continue;
                        }
                        map.insert(elem.partition(), elem.offset().to_raw().unwrap_or(-1));
                    }
                    break;
                }
                Err(e) => {
                    tracing::warn!(
                        "[Query] offsets_for_times(ts={}) attempt {}/2 failed: {}",
                        ts,
                        attempt,
                        e
                    );
                }
            }
        }
        if map.is_empty() {
            tracing::warn!(
                "[Query] offsets_for_times(ts={}) failed after retries, falling back to watermarks",
                ts
            );
        }
        map
    };

    let start_offsets = match start_time {
        Some(ts) if ts > 0 && !has_resume_cursor => Some(query_offsets_for_time(ts)),
        _ => None,
    };
    let end_offsets = match end_time {
        Some(ts) if ts > 0 && !has_resume_cursor => Some(query_offsets_for_time(ts)),
        _ => None,
    };
    let has_time_range = start_offsets.is_some() || end_offsets.is_some();
    let invalid_range = matches!((start_time, end_time), (Some(s), Some(e)) if s > e);

    let mut result = HashMap::with_capacity(partitions.len());
    let mut search_partitions = HashMap::new();
    let mut browse_partitions = HashMap::new();
    for &p in partitions {
        let (low, high) = watermarks[&p];
        let high_offset = high - 1;

        if let Some((options, base_cursor)) = search {
            let mut cursor = if search_resume {
                let mut cursor = base_cursor.partitions[&p].clone();
                apply_cursor_watermarks(&mut cursor, low, high, newest);
                cursor
            } else if low >= high || invalid_range {
                PartitionSearchCursor::new(low, low - 1, newest)
            } else {
                let mut start_offset = low;
                let mut end_offset = high_offset;
                if let Some(off) = specific_offset.filter(|off| *off >= 0) {
                    start_offset = off.max(low);
                } else if has_time_range {
                    start_offset = match &start_offsets {
                        Some(m) => match m.get(&p) {
                            Some(&raw) if raw >= 0 => raw.clamp(low, high_offset),
                            Some(_) => high_offset,
                            None => low,
                        },
                        None => low,
                    };
                    end_offset = match &end_offsets {
                        Some(m) => match m.get(&p) {
                            Some(&raw) if raw >= 0 => raw.saturating_sub(1).clamp(low, high_offset),
                            Some(_) => high_offset,
                            None => high_offset,
                        },
                        None => high_offset,
                    };
                    if start_offset > end_offset {
                        std::mem::swap(&mut start_offset, &mut end_offset);
                    }
                }
                PartitionSearchCursor::new(start_offset, end_offset, newest)
            };

            let window = plan_search_window(&mut cursor, options.scan_batch_size, newest);
            result.insert(
                p,
                match window {
                    Some((start_offset, end_offset)) => TimeRangeInfo {
                        start_offset,
                        end_offset,
                        low_watermark: low,
                        high_watermark: high,
                    },
                    None => empty_range(low, high),
                },
            );
            search_partitions.insert(p, cursor);
            continue;
        }

        if let Some((options, base_cursor)) = browse {
            let scan_newest = base_cursor.scan_newest;
            let mut state = if browse_resume {
                let mut state = base_cursor.partitions[&p].clone();
                apply_cursor_watermarks(&mut state.position, low, high, scan_newest);
                state
            } else {
                let position = if low >= high || invalid_range {
                    PartitionSearchCursor::new(low, low - 1, scan_newest)
                } else {
                    let mut start_offset = low;
                    let mut end_offset = high_offset;
                    if let Some(off) = specific_offset.filter(|off| *off >= 0) {
                        start_offset = off.max(low);
                    } else if has_time_range {
                        start_offset = match &start_offsets {
                            Some(m) => match m.get(&p) {
                                Some(&raw) if raw >= 0 => raw.clamp(low, high_offset),
                                Some(_) => high_offset,
                                None => low,
                            },
                            None => low,
                        };
                        end_offset = match &end_offsets {
                            Some(m) => match m.get(&p) {
                                Some(&raw) if raw >= 0 => {
                                    raw.saturating_sub(1).clamp(low, high_offset)
                                }
                                Some(_) => high_offset,
                                None => high_offset,
                            },
                            None => high_offset,
                        };
                        if start_offset > end_offset {
                            std::mem::swap(&mut start_offset, &mut end_offset);
                        }
                    }
                    PartitionSearchCursor::new(start_offset, end_offset, scan_newest)
                };
                PartitionBrowseCursor {
                    low_watermark: low,
                    high_watermark: high,
                    position,
                    remaining: max_messages,
                }
            };
            if state.remaining == 0 {
                state.position.done = true;
            }
            let page_limit = options.page_size.min(state.remaining);
            let window = if page_limit == 0 {
                None
            } else {
                plan_search_window(&mut state.position, page_limit, scan_newest)
            };
            result.insert(
                p,
                match window {
                    Some((start_offset, end_offset)) => TimeRangeInfo {
                        start_offset,
                        end_offset,
                        low_watermark: low,
                        high_watermark: high,
                    },
                    None => empty_range(low, high),
                },
            );
            browse_partitions.insert(p, state);
            continue;
        }

        // 非分页普通浏览保持原有语义；交互式流式列表使用上面的 browse 游标分支。
        if low >= high || invalid_range {
            result.insert(p, empty_range(low, high));
            continue;
        }
        if let Some(off) = specific_offset {
            if off >= 0 {
                result.insert(
                    p,
                    TimeRangeInfo {
                        start_offset: off,
                        end_offset: high_offset,
                        low_watermark: low,
                        high_watermark: high,
                    },
                );
                continue;
            }
        }
        if has_time_range {
            let mut start_off = match &start_offsets {
                Some(m) => match m.get(&p) {
                    Some(&raw) if raw >= 0 => raw.clamp(low, high_offset),
                    Some(_) => high_offset,
                    None => low,
                },
                None => low,
            };
            let mut end_off = match &end_offsets {
                Some(m) => match m.get(&p) {
                    Some(&raw) if raw >= 0 => raw.saturating_sub(1).clamp(low, high_offset),
                    Some(_) => high_offset,
                    None => high_offset,
                },
                None => high_offset,
            };
            if start_off > end_off {
                std::mem::swap(&mut start_off, &mut end_off);
            }
            if newest {
                let range_size = end_off - start_off + 1;
                let to_fetch = (max_messages as i64).min(range_size);
                start_off = (end_off - to_fetch + 1).max(start_off);
            }
            result.insert(
                p,
                TimeRangeInfo {
                    start_offset: start_off,
                    end_offset: end_off,
                    low_watermark: low,
                    high_watermark: high,
                },
            );
            continue;
        }

        let start_offset = if newest {
            (high_offset - (max_messages.saturating_sub(1)) as i64).max(low)
        } else {
            low
        };
        result.insert(
            p,
            TimeRangeInfo {
                start_offset,
                end_offset: high_offset,
                low_watermark: low,
                high_watermark: high,
            },
        );
    }

    Ok(CalculatedOffsets {
        ranges: result,
        search_partitions,
        browse_partitions,
    })
}

/// 归并堆节点：asc 时堆顶是最早消息（最小堆），desc 时堆顶是最晚消息（最大堆）
struct HeapEntry {
    desc: bool,
    timestamp: Option<i64>,
    offset: i64,
    part: usize, // 分区状态数组下标
    msg: crate::kafka::consumer::KafkaMessage,
}

impl HeapEntry {
    /// 升序基准比较：时间戳（None 排最后），再 offset
    fn asc_cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        match (self.timestamp, other.timestamp) {
            (Some(a), Some(b)) => a.cmp(&b),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        }
        .then_with(|| self.offset.cmp(&other.offset))
    }
}

impl Ord for HeapEntry {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        let c = self.asc_cmp(other);
        // BinaryHeap 弹出"最大"元素：asc 反转为最小堆，desc 保持最大堆
        if self.desc { c } else { c.reverse() }
    }
}

impl PartialOrd for HeapEntry {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Eq for HeapEntry {}

impl PartialEq for HeapEntry {
    fn eq(&self, other: &Self) -> bool {
        self.timestamp == other.timestamp && self.offset == other.offset
    }
}

/// 引擎回调返回值：Continue 继续拉取，Stop 表示下游关闭/取消（立即停止）
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Emit {
    Continue,
    Stop,
}

/// 将一个 inclusive offset 范围按消费方向切成连续的最多 `max_segments` 段。
/// 使用 i128 计算长度和边界，避免 high=i64::MAX 时 end+1、end-start+1 溢出。
/// 每段仍为 start <= end；newest 只决定段的分配顺序，Kafka 在段内始终向前读。
fn split_browse_offset_range(
    start: i64,
    end: i64,
    max_segments: usize,
    scan_newest: bool,
) -> Vec<(i64, i64)> {
    if start > end || max_segments == 0 {
        return Vec::new();
    }

    let length = i128::from(end) - i128::from(start) + 1;
    let count = length.min(max_segments as i128);
    let base = length / count;
    let remainder = length % count;
    let segment_size = |index: i128| base + i128::from(index < remainder);
    let segment_count = usize::try_from(count).expect("segment count must fit usize");
    let to_i64 = |offset: i128| {
        i64::try_from(offset).expect("split boundaries must stay inside the source i64 range")
    };
    let mut segments = Vec::with_capacity(segment_count);

    if scan_newest {
        let mut segment_end = i128::from(end);
        for index in 0..count {
            let segment_start = segment_end - segment_size(index) + 1;
            segments.push((to_i64(segment_start), to_i64(segment_end)));
            segment_end = segment_start - 1;
        }
    } else {
        let mut segment_start = i128::from(start);
        for index in 0..count {
            let segment_end = segment_start + segment_size(index) - 1;
            segments.push((to_i64(segment_start), to_i64(segment_end)));
            segment_start = segment_end + 1;
        }
    }
    segments
}

#[derive(Clone)]
struct BrowseShardPlan {
    shard_index: usize,
    ranges: HashMap<i32, TimeRangeInfo>,
    browse_partitions: HashMap<i32, PartitionBrowseCursor>,
}

/// 预先规划所有 consumer 的读取段。只有至少一个分区在该 shard 有范围时才生成计划，
/// 因此空分区或显式 offset 已越过 high watermark 时不会创建空 consumer。
fn plan_browse_shards(
    partitions: &[i32],
    ranges: &HashMap<i32, TimeRangeInfo>,
    browse_partitions: &HashMap<i32, PartitionBrowseCursor>,
    scan_newest: bool,
    max_consumers: usize,
) -> Vec<BrowseShardPlan> {
    let segments: HashMap<i32, Vec<(i64, i64)>> = partitions
        .iter()
        .map(|partition| {
            let state = &browse_partitions[partition];
            let range = &ranges[partition];
            let ranges = if state.remaining == 0 || state.position.done {
                Vec::new()
            } else {
                split_browse_offset_range(
                    range.start_offset,
                    range.end_offset,
                    max_consumers,
                    scan_newest,
                )
            };
            (*partition, ranges)
        })
        .collect();

    let mut plans = Vec::with_capacity(max_consumers);
    for shard_index in 0..max_consumers {
        let mut shard_ranges = HashMap::with_capacity(partitions.len());
        let mut shard_partitions = HashMap::with_capacity(partitions.len());
        let mut active = false;

        for partition in partitions {
            let source = &browse_partitions[partition];
            let source_range = &ranges[partition];
            let segment = segments[partition].get(shard_index).copied();
            let mut position = if let Some((start, end)) = segment {
                active = true;
                let mut position = PartitionSearchCursor::new(start, end, scan_newest);
                // 一个 consumer 的初始窗口就是整个分段，禁止再按 100 条切页。
                position.window_start = Some(start);
                position.window_end = Some(end);
                position.next_offset = start;
                position
            } else {
                PartitionSearchCursor::new(
                    source_range.low_watermark,
                    source_range.low_watermark.saturating_sub(1),
                    scan_newest,
                )
            };
            position.retention_truncated = source.position.retention_truncated;
            if segment.is_none() {
                // saturating_sub 在 i64::MIN 仍等于自身，显式保证空范围已完成。
                position.done = true;
            }
            let (start_offset, end_offset) = segment.unwrap_or((
                source_range.low_watermark,
                source_range.low_watermark.saturating_sub(1),
            ));
            shard_ranges.insert(
                *partition,
                TimeRangeInfo {
                    start_offset,
                    end_offset,
                    low_watermark: source_range.low_watermark,
                    high_watermark: source_range.high_watermark,
                },
            );
            shard_partitions.insert(
                *partition,
                PartitionBrowseCursor {
                    low_watermark: source.low_watermark,
                    high_watermark: source.high_watermark,
                    position,
                    // 每个 shard 都有独立的 inclusive 范围；总和不会超过源 remaining。
                    remaining: source.remaining,
                },
            );
        }

        if active {
            plans.push(BrowseShardPlan {
                shard_index,
                ranges: shard_ranges,
                browse_partitions: shard_partitions,
            });
        }
    }
    plans
}

/// 已完成 metadata/watermark/游标规划的 worker 输入。第一个 worker 复用规划 consumer，
/// 其余 worker 才新建 consumer，保证 Consumer 总数等于非空 shard 数而不是 shard 数 + 1。
struct PreparedBrowseQuery {
    consumer: Option<QueryConsumer>,
    ranges: HashMap<i32, TimeRangeInfo>,
    browse_partitions: HashMap<i32, PartitionBrowseCursor>,
    large_fetch: bool,
    shard_index: usize,
    /// 所有 worker 与规划阶段共享同一页的起始时间，不能把 85s 总上限重复计算 10 次。
    query_started_at: std::time::Instant,
}

struct QueryParams {
    brokers: String,
    topic: String,
    /// 目标分区；空 = 由查询 consumer 自己的 metadata 解析（复用同一连接，
    /// 省掉原实现为拿分区列表单独建 consumer 的一次 TCP 连接 + metadata RTT）
    partitions: Vec<i32>,
    /// 用户指定 offset（仅单分区查询有效）
    offset: Option<i64>,
    /// 每分区最多拉取条数
    max_messages: usize,
    start_time: Option<i64>,
    end_time: Option<i64>,
    search: Option<String>,
    search_in: Option<String>,
    fetch_mode: Option<String>,
    is_desc: bool,
    /// value 内联上限（流式列表路径 Some；导出等非流式路径 None 保留完整内容）
    truncate_value: Option<usize>,
    /// 分区解析完成回调（流式路径用来推迟发送 start 事件，带上准确的分区数）
    on_partitions_resolved: Option<Box<dyn FnOnce(usize) + Send>>,
    /// 流式列表由前端排序：命中即输出，不使用分区 pause/resume。
    /// 非流式/导出为 false，保留 K 路归并的有序输出。
    streaming_unordered: bool,
    /// 仅交互式关键词搜索启用。
    search_options: Option<SearchOptions>,
    /// 仅交互式普通浏览启用；非流式/导出始终为 None。
    browse_options: Option<BrowseOptions>,
    /// offset 窗口规划完成后、Fetch 开始前发送本页起始游标，供取消/失败重试固定快照。
    on_browse_page_start: Option<Box<dyn FnOnce(MessageBrowseCursor) + Send>>,
    progress_callback: Option<Box<dyn FnMut(SearchProgress) + Send>>,
    /// 仅并发浏览 worker 使用；普通查询从 metadata/watermark 规划开始。
    prepared_browse: Option<PreparedBrowseQuery>,
}

struct ParallelEmitState<'a> {
    emit: &'a mut (dyn FnMut(crate::kafka::consumer::KafkaMessage) -> Emit + Send + 'a),
    emitted_by_partition: HashMap<i32, usize>,
}

/// 并发 worker 的唯一消息出口。消息进入批次和完成计数必须在同一临界区内，
/// 否则 complete 的 actual_total、remaining 与前端实际收到的批次可能不一致。
fn emit_parallel_message(
    emitted: &Arc<Mutex<ParallelEmitState>>,
    cancel: &CancellationToken,
    message: crate::kafka::consumer::KafkaMessage,
) -> Emit {
    let result = {
        // 批次 Vec、batch_bytes、sent、schema 解码和分区计数在同一把锁内更新。
        // 不能用多个独立 batcher：complete 前的统一尾批会漏掉各 worker 的残余消息。
        let mut emitted = emitted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let count = emitted
            .emitted_by_partition
            .entry(message.partition)
            .or_insert(0);
        *count = count.saturating_add(1);
        (emitted.emit)(message)
    };
    if result == Emit::Stop {
        cancel.cancel();
    }
    result
}

struct ParallelProgressState {
    reports: HashMap<usize, SearchProgress>,
    /// 每个 shard 开始 Fetch 前负责的分区；未上报的 shard 必须仍视为等待中。
    initial_waiting_partitions: HashMap<usize, Vec<i32>>,
    callback: Option<Box<dyn FnMut(SearchProgress) + Send>>,
    partitions_total: usize,
    query_start: std::time::Instant,
}

impl ParallelProgressState {
    fn report(&mut self, shard_index: usize, progress: SearchProgress) {
        self.reports.insert(shard_index, progress);
        let Some(callback) = self.callback.as_mut() else {
            return;
        };
        let scanned_messages = self.reports.values().fold(0usize, |total, report| {
            total.saturating_add(report.scanned_messages)
        });
        let scanned_bytes = self.reports.values().fold(0u64, |total, report| {
            total.saturating_add(report.scanned_bytes)
        });
        let matched_messages = self.reports.values().fold(0usize, |total, report| {
            total.saturating_add(report.matched_messages)
        });
        let mut waiting_partitions: Vec<i32> = self
            .initial_waiting_partitions
            .iter()
            .flat_map(|(shard_index, initial)| {
                self.reports
                    .get(shard_index)
                    .map_or(initial, |report| &report.waiting_partitions)
                    .iter()
                    .copied()
            })
            .collect();
        waiting_partitions.sort_unstable();
        waiting_partitions.dedup();
        let partitions_completed = self
            .partitions_total
            .saturating_sub(waiting_partitions.len());
        callback(SearchProgress {
            scanned_messages,
            scanned_bytes,
            matched_messages,
            partitions_completed,
            partitions_total: self.partitions_total,
            waiting_partitions,
            elapsed_ms: self.query_start.elapsed().as_millis() as u64,
        });
    }
}

/// 首屏之后的大批量浏览：所有分区按同一 shard 编号组合，一个 worker 消费所有分区的该段。
/// 所有 worker 共用唯一的发送器锁；join 全部线程后才提交游标，调用方随后只 flush 一次尾批。
#[allow(clippy::too_many_arguments)]
fn run_parallel_browse(
    mut params: QueryParams,
    consumer: QueryConsumer,
    ranges: HashMap<i32, TimeRangeInfo>,
    browse_partitions: HashMap<i32, PartitionBrowseCursor>,
    base_browse_cursor: MessageBrowseCursor,
    query_start: std::time::Instant,
    cancel: CancellationToken,
    large_fetch: bool,
    emit: &mut (dyn FnMut(crate::kafka::consumer::KafkaMessage) -> Emit + Send),
) -> Result<QueryOutcome> {
    let scan_newest = base_browse_cursor.scan_newest;
    // 正常游标在大批量页满足 range_len <= remaining。异常/旧版半窗若不满足，
    // 各 shard 独立 remaining 可能叠加超额，必须保留单 consumer 的分区级总额度控制。
    let requires_serial_quota = params.partitions.iter().any(|partition| {
        let range = &ranges[partition];
        let state = &browse_partitions[partition];
        !state.position.done
            && range.start_offset <= range.end_offset
            && i128::from(range.end_offset) - i128::from(range.start_offset) + 1
                > state.remaining as i128
    });
    let plans = if requires_serial_quota {
        tracing::warn!(
            "[Query] parallel browse fallback: active offset window exceeds remaining quota"
        );
        Vec::new()
    } else {
        plan_browse_shards(
            &params.partitions,
            &ranges,
            &browse_partitions,
            scan_newest,
            BROWSE_PARALLEL_CONSUMERS,
        )
    };
    if plans.is_empty() {
        // 空范围或异常半窗的串行额度回退都复用规划 consumer，不再创建 worker。
        params.prepared_browse = Some(PreparedBrowseQuery {
            consumer: Some(consumer),
            ranges,
            browse_partitions,
            large_fetch,
            shard_index: 0,
            query_started_at: query_start,
        });
        return run_message_query_inner(params, cancel, emit);
    }

    tracing::info!(
        "[Query] parallel browse: topic={}, consumers={}, shards={:?}",
        params.topic,
        plans.len(),
        plans
            .iter()
            .map(|plan| plan.shard_index)
            .collect::<Vec<_>>()
    );

    let browse_options = params
        .browse_options
        .clone()
        .unwrap_or_else(|| unreachable!("parallel browse options checked by caller"));
    let progress = params.progress_callback.take().map(|callback| {
        let initial_waiting_partitions = plans
            .iter()
            .map(|plan| {
                let mut partitions: Vec<i32> = plan
                    .browse_partitions
                    .iter()
                    .filter(|(_, state)| !state.position.done && state.remaining > 0)
                    .map(|(partition, _)| *partition)
                    .collect();
                partitions.sort_unstable();
                (plan.shard_index, partitions)
            })
            .collect();
        Arc::new(Mutex::new(ParallelProgressState {
            reports: HashMap::new(),
            initial_waiting_partitions,
            callback: Some(callback),
            partitions_total: params.partitions.len(),
            query_start,
        }))
    });
    let emitted = Arc::new(Mutex::new(ParallelEmitState {
        emit,
        emitted_by_partition: HashMap::new(),
    }));
    // child token 允许某个 worker 的下游关闭/错误终止整组任务，而不污染调用方令牌状态。
    let worker_group_cancel = cancel.child_token();
    let mut planning_consumer = Some(consumer);

    let worker_results = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(plans.len());
        for plan in plans {
            let shard_index = plan.shard_index;
            let mut worker_cursor = base_browse_cursor.clone();
            worker_cursor.partitions = plan.browse_partitions.clone();
            let progress_callback = progress.as_ref().map(|progress| {
                let progress = Arc::clone(progress);
                Box::new(move |report: SearchProgress| {
                    let mut progress = progress
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    progress.report(shard_index, report);
                }) as Box<dyn FnMut(SearchProgress) + Send>
            });
            let worker_params = QueryParams {
                brokers: params.brokers.clone(),
                topic: params.topic.clone(),
                partitions: params.partitions.clone(),
                offset: params.offset,
                max_messages: params.max_messages,
                start_time: params.start_time,
                end_time: params.end_time,
                search: params.search.clone(),
                search_in: params.search_in.clone(),
                fetch_mode: params.fetch_mode.clone(),
                is_desc: params.is_desc,
                truncate_value: params.truncate_value,
                on_partitions_resolved: None,
                streaming_unordered: params.streaming_unordered,
                search_options: None,
                browse_options: Some(BrowseOptions {
                    page_size: browse_options.page_size,
                    cursor: Some(worker_cursor),
                }),
                on_browse_page_start: None,
                progress_callback,
                prepared_browse: Some(PreparedBrowseQuery {
                    consumer: planning_consumer.take(),
                    ranges: plan.ranges,
                    browse_partitions: plan.browse_partitions,
                    large_fetch,
                    shard_index,
                    query_started_at: query_start,
                }),
            };

            let worker_cancel = worker_group_cancel.clone();
            let emit_cancel = worker_cancel.clone();
            let error_cancel = worker_cancel.clone();
            let emitted = Arc::clone(&emitted);
            handles.push((
                shard_index,
                scope.spawn(move || {
                    let mut worker_emit = move |message: crate::kafka::consumer::KafkaMessage| {
                        emit_parallel_message(&emitted, &emit_cancel, message)
                    };
                    let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                        || run_message_query_inner(worker_params, worker_cancel, &mut worker_emit),
                    )) {
                        Ok(result) => result,
                        Err(_) => Err(AppError::Internal(format!(
                            "Parallel browse worker {} panicked",
                            shard_index
                        ))),
                    };
                    if result.is_err() {
                        // Err 和 panic 都必须立即唤醒同组 worker，不能等其他 shard 自然超时。
                        error_cancel.cancel();
                    }
                    result
                }),
            ));
        }

        handles
            .into_iter()
            .map(|(shard_index, handle)| match handle.join() {
                Ok(result) => result,
                Err(_) => Err(AppError::Internal(format!(
                    "Parallel browse worker {} panicked",
                    shard_index
                ))),
            })
            .collect::<Vec<_>>()
    });

    // 即使某个 worker 失败也已 join 全部线程，保证不会有脱离生命周期的后台发送。
    let mut worker_outcomes = Vec::with_capacity(worker_results.len());
    let mut first_error = None;
    for result in worker_results {
        match result {
            Ok(outcome) => worker_outcomes.push(outcome),
            Err(error) => {
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
        }
    }
    if let Some(error) = first_error {
        return Err(error);
    }

    let emitted_by_partition = emitted
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .emitted_by_partition
        .clone();
    let sent = emitted_by_partition
        .values()
        .fold(0usize, |total, count| total.saturating_add(*count));
    let page_complete = worker_outcomes.iter().all(|outcome| {
        outcome
            .browse
            .as_ref()
            .is_some_and(|browse| browse.page_complete)
    });
    let worker_made_progress = worker_outcomes.iter().any(|outcome| {
        outcome
            .browse
            .as_ref()
            .is_some_and(|browse| browse.made_progress)
    });

    let mut final_cursor = base_browse_cursor;
    final_cursor.partitions = browse_partitions;
    let mut completed_windows = 0usize;
    if page_complete {
        for (partition, state) in &mut final_cursor.partitions {
            if !state.position.done && state.position.window_start.is_some() {
                complete_search_window(&mut state.position, scan_newest);
                completed_windows += 1;
            }
            let emitted = emitted_by_partition.get(partition).copied().unwrap_or(0);
            state.remaining = state.remaining.saturating_sub(emitted);
            if state.remaining == 0 {
                state.position.done = true;
            }
        }
    }
    let partitions_completed = final_cursor
        .partitions
        .values()
        .filter(|state| state.position.done)
        .count();
    let partitions_total = final_cursor.partitions.len();
    let complete = page_complete && partitions_completed == partitions_total;
    let has_more = !complete;
    let retention_truncated = final_cursor
        .partitions
        .values()
        .any(|state| state.position.retention_truncated);
    let next_cursor = if page_complete && has_more {
        let mut next_cursor = final_cursor.clone();
        next_cursor.completed_pages = next_cursor.completed_pages.saturating_add(1);
        Some(next_cursor)
    } else {
        None
    };
    let stop_reason = if page_complete {
        if complete {
            "complete"
        } else {
            "page_complete"
        }
    } else {
        ["client_closed", "timeout", "cancelled"]
            .into_iter()
            .find(|reason| {
                worker_outcomes.iter().any(|outcome| {
                    outcome
                        .browse
                        .as_ref()
                        .is_some_and(|browse| browse.stop_reason == *reason)
                })
            })
            .unwrap_or("page_incomplete")
    };

    tracing::info!(
        "[Query] parallel browse done: sent={}, consumers={}, page_complete={}, complete={}",
        sent,
        worker_outcomes.len(),
        page_complete,
        complete
    );
    Ok(QueryOutcome {
        sent,
        search: None,
        browse: Some(BrowseQueryOutcome {
            page_complete,
            complete,
            has_more,
            next_cursor,
            made_progress: sent > 0 || completed_windows > 0 || worker_made_progress,
            partitions_completed,
            partitions_total,
            stop_reason,
            retention_truncated,
            elapsed_ms: query_start.elapsed().as_millis() as u64,
        }),
    })
}

/// 消息查询引擎：默认单 consumer 读取所有分区；大批量普通浏览在规划后切换分段并发。
/// 流式列表命中即输出；非流式/导出保留 K 路归并有序输出。
/// 阻塞实现，调用方必须用 spawn_blocking 包裹。返回发送条数及可选搜索进度/游标。
fn run_message_query(
    params: QueryParams,
    cancel: CancellationToken,
    mut emit: impl FnMut(crate::kafka::consumer::KafkaMessage) -> Emit + Send,
) -> Result<QueryOutcome> {
    run_message_query_inner(params, cancel, &mut emit)
}

/// 内部使用动态回调，worker 递归进入已规划路径时不会扩张泛型类型；回调必须 Send，
/// 并发分支才能用互斥锁安全地共享唯一 StreamBatcher。
fn run_message_query_inner(
    mut params: QueryParams,
    cancel: CancellationToken,
    emit: &mut (dyn FnMut(crate::kafka::consumer::KafkaMessage) -> Emit + Send),
) -> Result<QueryOutcome> {
    use rdkafka::consumer::Consumer;
    use rdkafka::{Message, TopicPartitionList};
    use std::time::{Duration, Instant};

    let mut prepared_browse = params.prepared_browse.take();
    let query_start = prepared_browse
        .as_ref()
        .map_or_else(Instant::now, |prepared| prepared.query_started_at);
    let is_prepared_worker = prepared_browse.is_some();
    let newest = params.fetch_mode.as_deref() != Some("oldest");
    let fetch_mode = if newest { "newest" } else { "oldest" }.to_string();
    let search_in = params.search_in.as_deref().unwrap_or("all").to_string();
    tracing::info!(
        "[Query] topic={}, partitions={:?}, max_messages={}/partition, fetch_mode={:?}, desc={}, resumable_search={}, paged_browse={}",
        params.topic, params.partitions, params.max_messages, params.fetch_mode, params.is_desc,
        params.search_options.is_some(), params.browse_options.is_some()
    );

    let unique_suffix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let shard_suffix = prepared_browse
        .as_ref()
        .map_or_else(String::new, |prepared| {
            format!("-shard-{}", prepared.shard_index)
        });
    let group_id = format!(
        "kafka-mgr-query-{}-{}{}",
        std::process::id(),
        unique_suffix,
        shard_suffix
    );
    let large_fetch = prepared_browse.as_ref().map_or_else(
        || {
            if let Some(options) = params.browse_options.as_ref() {
                options.page_size > 1000
            } else {
                params
                    .search_options
                    .as_ref()
                    .map_or(params.max_messages > 1000, |options| {
                        options.scan_batch_size > 1000
                    })
            }
        },
        |prepared| prepared.large_fetch,
    );
    let consumer: QueryConsumer = match prepared_browse
        .as_mut()
        .and_then(|prepared| prepared.consumer.take())
    {
        Some(consumer) => consumer,
        None => {
            let mut cfg = build_query_consumer_config(&params.brokers, &group_id, large_fetch);
            if params.browse_options.is_some() {
                // 页内 retention 不得被 earliest 静默跳过；报错后从本页起始游标重试并显式裁剪。
                cfg.set("auto.offset.reset", "error");
            }
            cfg.set("statistics.interval.ms", "2000");
            cfg.create_with_context(QueryConsumerContext)?
        }
    };
    let mut t_phase = Instant::now();

    if params.partitions.is_empty() {
        params.partitions = resolve_partitions(&consumer, &params.topic)?;
    }
    if let Some(cb) = params.on_partitions_resolved.take() {
        cb(params.partitions.len());
    }

    // 初始搜索建立固定 high-watermark 的逻辑边界；续扫严格校验查询指纹。
    let base_search_cursor = match &params.search_options {
        Some(options) => {
            let keyword = params.search.as_deref().unwrap_or_default();
            let cursor = match &options.cursor {
                Some(cursor) => {
                    validate_search_cursor(
                        cursor,
                        &params.topic,
                        keyword,
                        &search_in,
                        &fetch_mode,
                        params.start_time,
                        params.end_time,
                        &params.partitions,
                    )?;
                    cursor.clone()
                }
                None => MessageSearchCursor {
                    version: SEARCH_CURSOR_VERSION,
                    topic: params.topic.clone(),
                    search: keyword.to_string(),
                    search_in: search_in.clone(),
                    fetch_mode: fetch_mode.clone(),
                    start_time: params.start_time,
                    end_time: params.end_time,
                    partitions: HashMap::new(),
                },
            };
            Some(cursor)
        }
        None => None,
    };

    // 普通浏览与搜索使用独立协议；首页和续页都严格校验固定查询指纹。
    let base_browse_cursor = match &params.browse_options {
        Some(options) => {
            let cursor = match &options.cursor {
                Some(cursor) => {
                    validate_browse_cursor(
                        cursor,
                        &params.topic,
                        &fetch_mode,
                        params.start_time,
                        params.end_time,
                        params.offset,
                        params.max_messages,
                        &params.partitions,
                    )?;
                    cursor.clone()
                }
                None => MessageBrowseCursor {
                    version: BROWSE_CURSOR_VERSION,
                    topic: params.topic.clone(),
                    fetch_mode: fetch_mode.clone(),
                    start_time: params.start_time,
                    end_time: params.end_time,
                    specific_offset: params.offset,
                    max_messages: params.max_messages,
                    completed_pages: 0,
                    scan_newest: browse_scan_newest(&fetch_mode, params.offset),
                    partitions: HashMap::new(),
                },
            };
            Some(cursor)
        }
        None => None,
    };

    let max_scan_messages = params.search_options.as_ref().map(|options| {
        options
            .max_scan_messages
            .unwrap_or_else(|| {
                options
                    .scan_batch_size
                    .saturating_mul(params.partitions.len())
            })
            .max(1)
    });
    let max_results = params.search_options.as_ref().map(|options| {
        options
            .max_results
            .unwrap_or_else(|| params.max_messages.saturating_mul(params.partitions.len()))
            .max(1)
    });
    let max_scan_bytes = params
        .search_options
        .as_ref()
        .map(|options| options.max_scan_bytes);
    let max_scan_duration = params
        .search_options
        .as_ref()
        .map(|options| Duration::from_millis(options.max_scan_duration_ms));

    let calculated = match prepared_browse {
        Some(prepared) => CalculatedOffsets {
            ranges: prepared.ranges,
            search_partitions: HashMap::new(),
            browse_partitions: prepared.browse_partitions,
        },
        None => calculate_offsets_batch(
            &consumer,
            &params.topic,
            &params.partitions,
            params.max_messages,
            params.offset,
            params.start_time,
            params.end_time,
            params.fetch_mode.as_deref(),
            params
                .search_options
                .as_ref()
                .zip(base_search_cursor.as_ref()),
            params
                .browse_options
                .as_ref()
                .zip(base_browse_cursor.as_ref()),
        )?,
    };
    let ranges = calculated.ranges;
    let mut search_partitions = calculated.search_partitions;
    let mut browse_partitions = calculated.browse_partitions;
    if let (Some(base_cursor), Some(callback)) = (
        base_browse_cursor.as_ref(),
        params.on_browse_page_start.take(),
    ) {
        let mut page_start_cursor = base_cursor.clone();
        page_start_cursor.partitions = browse_partitions.clone();
        callback(page_start_cursor);
    }
    if !is_prepared_worker
        && params
            .browse_options
            .as_ref()
            .is_some_and(|options| options.use_parallel_consumers(params.max_messages))
    {
        return run_parallel_browse(
            params,
            consumer,
            ranges,
            browse_partitions,
            base_browse_cursor
                .unwrap_or_else(|| unreachable!("parallel browse always has a base cursor")),
            query_start,
            cancel,
            large_fetch,
            emit,
        );
    }
    let t_offsets = t_phase.elapsed();
    t_phase = Instant::now();

    struct PState {
        partition: i32,
        start_offset: i64,
        end_offset: i64,
        remaining: usize,
        done: bool,
        in_heap: usize,
        search: Option<PartitionSearchCursor>,
        browse: Option<PartitionBrowseCursor>,
    }
    let mut states: Vec<PState> = Vec::with_capacity(params.partitions.len());
    let mut part_index: HashMap<i32, usize> = HashMap::with_capacity(params.partitions.len());
    let mut tpl = TopicPartitionList::new();
    let mut active_count = 0usize;
    for &p in &params.partitions {
        let tr = &ranges[&p];
        let search = search_partitions.remove(&p);
        let browse = browse_partitions.remove(&p);
        let page_remaining = browse.as_ref().map_or(params.max_messages, |state| {
            params
                .browse_options
                .as_ref()
                .map_or(params.max_messages, |options| options.page_size)
                .min(state.remaining)
        });
        let done = page_remaining == 0
            || tr.start_offset > tr.end_offset
            || tr.high_watermark <= tr.low_watermark
            || tr.start_offset >= tr.high_watermark
            || search.as_ref().is_some_and(|cursor| cursor.done)
            || browse.as_ref().is_some_and(|state| state.position.done);
        if !done {
            tpl.add_partition_offset(&params.topic, p, rdkafka::Offset::Offset(tr.start_offset))?;
            active_count += 1;
        }
        states.push(PState {
            partition: p,
            start_offset: tr.start_offset,
            end_offset: tr.end_offset,
            // 搜索保留每分区结果上限；普通浏览 remaining 是本页额度，
            // 游标中的 remaining 才表示整个会话的剩余额度。
            remaining: page_remaining,
            done,
            in_heap: 0,
            search,
            browse,
        });
        part_index.insert(p, states.len() - 1);
    }

    if active_count > 0 {
        consumer.assign(&tpl)?;
    }
    tracing::info!(
        "[Query] setup done in {:?}: offsets_calc={:?}, assign={:?}, active_partitions={}",
        query_start.elapsed(),
        t_offsets,
        t_phase.elapsed(),
        active_count
    );
    // 扫描预算只约束实际 Fetch/poll 阶段。metadata、offsets_for_times 和 assign 在慢集群上
    // 可能超过 10s，不能把这些准备耗时算成“扫描零进展”；总时长仍受 MAX_QUERY_TIME_SECS 限制。
    let scan_started_at = Instant::now();

    let search_term = params
        .search
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(prepare_search_term);
    let streaming_unordered = params.streaming_unordered;
    let browse_newest = base_browse_cursor
        .as_ref()
        .map_or(newest, |cursor| cursor.scan_newest);
    let desc = params.is_desc;
    let mut heap: BinaryHeap<HeapEntry> = if streaming_unordered {
        BinaryHeap::new()
    } else {
        BinaryHeap::with_capacity(states.len())
    };
    let mut unrepresented = if streaming_unordered { 0 } else { active_count };
    let mut sent = 0usize;
    let mut matched_messages = 0usize;
    let mut scanned_messages = 0usize;
    let mut completed_windows = 0usize;
    let mut total_bytes = 0u64;
    let mut stopped = false;
    let mut stop_reason: Option<&'static str> = None;
    let mut got_any = false;
    let mut last_msg_at = Instant::now();
    let mut last_progress_at = Instant::now();
    let mut consecutive_errors = 0u32;
    let mut progress_callback = params.progress_callback.take();

    macro_rules! mark_done {
        ($idx:expr) => {{
            let st = &mut states[$idx];
            if !st.done {
                st.done = true;
                active_count -= 1;
                if !streaming_unordered && st.in_heap == 0 {
                    unrepresented -= 1;
                }
            }
        }};
    }
    macro_rules! finish_cursor_window {
        ($idx:expr) => {{
            if states[$idx].search.is_some() {
                if let Some(cursor) = states[$idx].search.as_mut() {
                    complete_search_window(cursor, newest);
                    completed_windows += 1;
                }
                mark_done!($idx);
            } else if states[$idx].browse.is_some() {
                {
                    let state = states[$idx].browse.as_mut().unwrap_or_else(|| {
                        unreachable!("browse state checked above")
                    });
                    complete_browse_window(state, browse_newest);
                }
                completed_windows += 1;
                mark_done!($idx);
            } else {
                mark_done!($idx);
            }
        }};
    }
    macro_rules! report_progress {
        () => {{
            if let Some(callback) = progress_callback.as_mut() {
                let partitions_completed = states
                    .iter()
                    .filter(|state| {
                        if let Some(cursor) = state.search.as_ref() {
                            cursor.done
                        } else if let Some(cursor) = state.browse.as_ref() {
                            cursor.position.done
                        } else {
                            state.done
                        }
                    })
                    .count();
                let waiting_partitions = states
                    .iter()
                    .filter(|state| !state.done)
                    .map(|state| state.partition)
                    .collect();
                callback(SearchProgress {
                    scanned_messages,
                    scanned_bytes: total_bytes,
                    matched_messages,
                    partitions_completed,
                    partitions_total: states.len(),
                    waiting_partitions,
                    elapsed_ms: query_start.elapsed().as_millis() as u64,
                });
            }
        }};
    }

    // 游标只在消息实际处理时推进；每页结束关闭 consumer，下页从已提交游标重新 assign。
    macro_rules! process_message {
        ($label:lifetime, $msg:expr) => {{
            let msg = $msg;
            total_bytes = total_bytes.saturating_add(
                (msg.payload().map_or(0, |p| p.len()) + msg.key().map_or(0, |k| k.len())) as u64,
            );

            let idx = match part_index.get(&msg.partition()) {
                Some(&i) => i,
                None => continue $label,
            };
            if states[idx].done {
                continue $label;
            }
            let msg_offset = msg.offset();
            if msg_offset < states[idx].start_offset {
                continue $label;
            }
            if msg_offset > states[idx].end_offset {
                if states[idx].search.is_some() || states[idx].browse.is_some() {
                    finish_cursor_window!(idx);
                } else {
                    mark_done!(idx);
                }
                continue $label;
            }

            if states[idx].search.is_some() || states[idx].browse.is_some() {
                scanned_messages += 1;
                if let Some(cursor) = states[idx].search.as_mut() {
                    cursor.next_offset = msg_offset.saturating_add(1);
                } else if let Some(state) = states[idx].browse.as_mut() {
                    state.position.next_offset = msg_offset.saturating_add(1);
                }
            }

            let ts = msg.timestamp().to_millis();
            let mut matches = true;
            if let (Some(start), Some(t)) = (params.start_time, ts) {
                if t < start {
                    matches = false;
                }
            }
            if let (Some(end), Some(t)) = (params.end_time, ts) {
                if t > end {
                    if states[idx].search.is_none() && states[idx].browse.is_none() {
                        // 非分页普通浏览保留原有的时间单调性快速结束优化。
                        mark_done!(idx);
                        continue $label;
                    }
                    // 游标查询按 offset 完整扫描，不能因乱序时间戳漏消息。
                    matches = false;
                }
            }
            if matches {
                if let Some(term) = &search_term {
                    matches = message_matches_search(
                        msg.key(),
                        msg.payload(),
                        term,
                        params.search_in.as_deref(),
                    );
                }
            }

            if matches {
                let (key, _) = convert_payload(msg.key(), None);
                let (value, value_truncated) =
                    convert_payload(msg.payload(), params.truncate_value);
                let kafka_msg = crate::kafka::consumer::KafkaMessage {
                    partition: msg.partition(),
                    offset: msg_offset,
                    key,
                    value,
                    timestamp: ts,
                    value_truncated,
                };
                let reached_limit = {
                    let st = &mut states[idx];
                    st.remaining = st.remaining.saturating_sub(1);
                    if let Some(state) = st.browse.as_mut() {
                        state.remaining = state.remaining.saturating_sub(1);
                        if state.remaining == 0 {
                            state.position.done = true;
                        }
                    }
                    st.remaining == 0
                };
                matched_messages += 1;

                if streaming_unordered {
                    // 流式列表由前端排序：任何分区命中都立即进入推送批次。
                    sent += 1;
                    if let Emit::Stop = emit(kafka_msg) {
                        stopped = true;
                        stop_reason = Some("client_closed");
                        break $label;
                    }
                } else {
                    // 非流式/导出仍按 (timestamp, offset) 做 K 路归并。
                    let st = &mut states[idx];
                    if st.in_heap == 0 {
                        unrepresented -= 1;
                    }
                    st.in_heap += 1;
                    heap.push(HeapEntry {
                        desc,
                        timestamp: ts,
                        offset: msg_offset,
                        part: idx,
                        msg: kafka_msg,
                    });
                }

                if reached_limit {
                    mark_done!(idx);
                }
            }

            // 到达 inclusive 窗口尾即可结束，无需再等待下一条或 PartitionEOF。
            if (states[idx].search.is_some() || states[idx].browse.is_some())
                && msg_offset >= states[idx].end_offset
            {
                finish_cursor_window!(idx);
            }
            if last_progress_at.elapsed() >= Duration::from_millis(500) {
                report_progress!();
                last_progress_at = Instant::now();
            }
        }};
    }

    'query_loop: while active_count > 0 {
        if cancel.is_cancelled() {
            tracing::info!("[Query] cancelled by client, sent={}", sent);
            stop_reason = Some("cancelled");
            break;
        }

        if !streaming_unordered && unrepresented == 0 {
            // 非流式/导出：所有活跃分区都有候选时才弹出，保持原有归并顺序。
            if let Some(top) = heap.pop() {
                let st = &mut states[top.part];
                st.in_heap -= 1;
                if !st.done && st.in_heap == 0 {
                    unrepresented += 1;
                }
                sent += 1;
                if let Emit::Stop = emit(top.msg) {
                    stopped = true;
                    stop_reason = Some("client_closed");
                    break;
                }
                continue;
            }
        }

        if active_count == 0 {
            break;
        }

        if let Some(limit) = max_scan_messages {
            if scanned_messages >= limit {
                stop_reason = Some("message_budget");
                break;
            }
        }
        if let Some(limit) = max_scan_bytes {
            if total_bytes >= limit {
                stop_reason = Some("byte_budget");
                break;
            }
        }
        if let Some(limit) = max_results {
            if matched_messages >= limit {
                stop_reason = Some("result_limit");
                break;
            }
        }
        if let Some(limit) = max_scan_duration {
            if scan_started_at.elapsed() >= limit {
                stop_reason = Some("time_budget");
                break;
            }
        }

        let stall_limit = if got_any {
            STARVATION_SECS
        } else {
            FIRST_MESSAGE_TIMEOUT_SECS
        };
        if query_start.elapsed() >= Duration::from_secs(MAX_QUERY_TIME_SECS)
            || last_msg_at.elapsed() >= Duration::from_secs(stall_limit)
        {
            tracing::warn!(
                "[Query] timeout fallback: sent={}, active_partitions={}",
                sent,
                active_count
            );
            stop_reason = Some("timeout");
            break;
        }

        match consumer.poll(Duration::from_millis(200)) {
            Some(Ok(msg)) => {
                if !got_any {
                    tracing::info!("[Query] first message at {:?}", query_start.elapsed());
                }
                got_any = true;
                last_msg_at = Instant::now();
                consecutive_errors = 0;

                process_message!('query_loop, msg);
            }
            Some(Err(rdkafka::error::KafkaError::PartitionEOF(p))) => {
                if let Some(&idx) = part_index.get(&p) {
                    if !states[idx].done {
                        tracing::debug!("[Query] partition {} reached EOF", p);
                        if states[idx].search.is_some() || states[idx].browse.is_some() {
                            finish_cursor_window!(idx);
                        } else {
                            mark_done!(idx);
                        }
                    }
                }
            }
            Some(Err(
                e @ rdkafka::error::KafkaError::MessageConsumption(
                    rdkafka::types::RDKafkaErrorCode::OffsetOutOfRange,
                ),
            )) => {
                tracing::warn!(
                    "[Query] offset out of range during paged browse; retry from page-start cursor: {}",
                    e
                );
                return Err(AppError::Kafka(e));
            }
            Some(Err(e)) => {
                consecutive_errors += 1;
                tracing::warn!(
                    "[Query] poll error ({} consecutive): {}",
                    consecutive_errors,
                    e
                );
                if consecutive_errors >= 50 {
                    return Err(AppError::Kafka(e));
                }
            }
            None => {}
        }

        // 即使没有新消息也周期上报，慢分区列表不能只在收到 batch 后更新。
        if last_progress_at.elapsed() >= Duration::from_millis(500) {
            report_progress!();
            last_progress_at = Instant::now();
        }
    }

    if !streaming_unordered && !stopped {
        while let Some(top) = heap.pop() {
            sent += 1;
            if let Emit::Stop = emit(top.msg) {
                stop_reason = Some("client_closed");
                break;
            }
        }
    }
    report_progress!();

    let elapsed = query_start.elapsed();
    let search = match base_search_cursor {
        Some(mut cursor) => {
            cursor.partitions = states
                .iter()
                .filter_map(|state| state.search.clone().map(|search| (state.partition, search)))
                .collect();
            let partitions_completed = cursor
                .partitions
                .values()
                .filter(|partition| partition.done)
                .count();
            let partitions_total = cursor.partitions.len();
            let complete = partitions_completed == partitions_total;
            let has_more = !complete;
            let retention_truncated = cursor
                .partitions
                .values()
                .any(|partition| partition.retention_truncated);
            let mut reason = stop_reason.unwrap_or(if complete {
                "complete"
            } else {
                "batch_complete"
            });
            if has_more
                && max_results.is_some_and(|limit| matched_messages >= limit)
                && matches!(reason, "complete" | "batch_complete")
            {
                reason = "result_limit";
            }
            let next_cursor = if has_more { Some(cursor) } else { None };
            Some(SearchQueryOutcome {
                complete,
                has_more,
                next_cursor,
                scanned_messages,
                scanned_bytes: total_bytes,
                matched_messages,
                made_progress: search_batch_made_progress(scanned_messages, completed_windows),
                partitions_completed,
                partitions_total,
                stop_reason: reason,
                retention_truncated,
                elapsed_ms: elapsed.as_millis() as u64,
            })
        }
        None => None,
    };
    let browse = match base_browse_cursor {
        Some(mut cursor) => {
            cursor.partitions = states
                .iter()
                .filter_map(|state| {
                    state
                        .browse
                        .clone()
                        .map(|browse| (state.partition, browse))
                })
                .collect();
            let partitions_completed = cursor
                .partitions
                .values()
                .filter(|partition| partition.position.done)
                .count();
            let partitions_total = cursor.partitions.len();
            let complete = partitions_completed == partitions_total;
            let has_more = !complete;
            let page_complete = active_count == 0 && stop_reason.is_none();
            let retention_truncated = cursor
                .partitions
                .values()
                .any(|partition| partition.position.retention_truncated);
            let next_cursor = if page_complete && has_more {
                let mut next_cursor = cursor.clone();
                next_cursor.completed_pages = next_cursor.completed_pages.saturating_add(1);
                Some(next_cursor)
            } else {
                None
            };
            Some(BrowseQueryOutcome {
                page_complete,
                complete,
                has_more,
                next_cursor,
                made_progress: search_batch_made_progress(scanned_messages, completed_windows),
                partitions_completed,
                partitions_total,
                stop_reason: stop_reason.unwrap_or(if complete {
                    "complete"
                } else {
                    "page_complete"
                }),
                retention_truncated,
                elapsed_ms: elapsed.as_millis() as u64,
            })
        }
        None => None,
    };

    let total_mb = total_bytes as f64 / (1024.0 * 1024.0);
    tracing::info!(
        "[Query] done: sent={} scanned={} from {} partitions in {:?} (fetched {:.1} MB, {:.2} MB/s), reason={:?}",
        sent, scanned_messages, params.partitions.len(), elapsed, total_mb,
        total_mb / elapsed.as_secs_f64().max(0.001), stop_reason
    );
    Ok(QueryOutcome { sent, search, browse })
}

/// 流式查询的批次发送器：攒批 + try_send 背压
/// 不能用 blocking_send/send().await——channel 满时取消信号无法唤醒，会造成死锁
struct StreamBatcher {
    tx: mpsc::Sender<StreamEvent>,
    cancel: CancellationToken,
    batch: Vec<Value>,
    /// 首批 100 条后立即展示；首次 flush 后切换为 500 条批次。
    first_batch: bool,
    /// 当前批的字节数估计（key+value）：大 value 查询时按条数攒批内存不可控
    batch_bytes: usize,
    sent: usize,
    /// 目标总数（分区解析完成后才有准确值），随批事件带给前端做进度
    total: Arc<AtomicUsize>,
    /// Schema Registry 解码（schema_type, schema_json），与非流式列表路径行为一致
    schema: Option<(String, String)>,
}

impl StreamBatcher {
    fn emit(&mut self, mut msg: crate::kafka::consumer::KafkaMessage) -> Emit {
        if let (Some((ref ty, ref js)), Some(v)) = (&self.schema, &msg.value) {
            if let Some(decoded) = try_decode_schema_value(ty, js, v) {
                msg.value = Some(decoded);
            }
        }
        self.batch_bytes += msg.key.as_deref().map_or(0, str::len)
            + msg.value.as_deref().map_or(0, str::len);
        self.batch.push(msg.to_json_value());
        self.sent += 1;
        let batch_size = if self.first_batch {
            STREAM_INITIAL_BATCH_SIZE
        } else {
            STREAM_BATCH_SIZE
        };
        if self.batch.len() >= batch_size || self.batch_bytes >= STREAM_BATCH_BYTES {
            return self.flush();
        }
        Emit::Continue
    }

    fn flush(&mut self) -> Emit {
        if self.batch.is_empty() {
            return Emit::Continue;
        }
        let messages = std::mem::replace(&mut self.batch, Vec::with_capacity(STREAM_BATCH_SIZE));
        self.first_batch = false;
        self.batch_bytes = 0;
        let data = serde_json::json!({
            "messages": messages,
            "progress": self.sent,
            "total": self.total.load(Ordering::Relaxed),
        });
        let mut evt = StreamEvent::new("batch", data);
        // 背压：channel 满时等待并响应取消
        loop {
            if self.cancel.is_cancelled() {
                return Emit::Stop;
            }
            match self.tx.try_send(evt) {
                Ok(()) => return Emit::Continue,
                Err(mpsc::error::TrySendError::Full(e)) => {
                    evt = e;
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(mpsc::error::TrySendError::Closed(_)) => return Emit::Stop,
            }
        }
    }
}

/// 流式消息获取：默认单 consumer 全分区读取，大批量浏览首屏后分段并发。
/// 命中即输出；首批 100 条、后续 500 条/8MiB 推送。
/// 列表顺序由前端排序；普通浏览每页独立 consumer，不使用 pause/resume。
/// 返回实际发送的消息条数（由调用方写入 complete 事件的 actual_total）
///
/// start 事件在引擎解析完分区后发送（带准确的分区数/total_target）：分区解析已合并进
/// 查询 consumer（省一条 TCP 连接 + metadata RTT），此处不再预知分区数
async fn fetch_messages_streaming_sse(
    brokers: &str,
    topic: &str,
    partition: Option<i32>,
    offset: Option<i64>,
    max_messages: usize,
    start_time: Option<i64>,
    end_time: Option<i64>,
    search: Option<String>,
    search_in: Option<String>,
    fetch_mode: Option<&str>,
    sort: Option<&str>,
    partitions_hint: Option<Vec<i32>>,
    schema_info: Option<(String, String)>,
    search_options: Option<SearchOptions>,
    browse_options: Option<BrowseOptions>,
    sse_tx: mpsc::Sender<StreamEvent>,
    cancel_token: CancellationToken,
) -> Result<QueryOutcome> {
    let query_start = std::time::Instant::now();
    let is_desc = sort == Some("desc") || (sort.is_none() && fetch_mode != Some("oldest"));
    let has_filter = search.as_deref().is_some_and(|keyword| !keyword.is_empty())
        || start_time.is_some()
        || end_time.is_some();
    let search_mode = search_options.is_some();
    let browse_mode = browse_options.is_some();
    let scan_batch_size = search_options.as_ref().map_or_else(
        || {
            browse_options
                .as_ref()
                .map_or(max_messages, |options| options.page_size)
        },
        |options| options.scan_batch_size,
    );
    let resume_partitions = search_options
        .as_ref()
        .and_then(|options| options.cursor.as_ref())
        .map(|cursor| {
            let mut partitions: Vec<i32> = cursor.partitions.keys().copied().collect();
            partitions.sort_unstable();
            partitions
        })
        .or_else(|| {
            browse_options
                .as_ref()
                .and_then(|options| options.cursor.as_ref())
                .map(|cursor| {
                    let mut partitions: Vec<i32> = cursor.partitions.keys().copied().collect();
                    partitions.sort_unstable();
                    partitions
                })
        });

    // 续扫以游标中的分区快照为准；首查优先使用前端已加载的分区列表。
    let partitions: Vec<i32> = match resume_partitions {
        Some(partitions) => partitions,
        None => match partition {
            Some(p) => vec![p],
            None => match partitions_hint {
                Some(ref hint) if !hint.is_empty() => hint.clone(),
                _ => Vec::new(),
            },
        },
    };

    // 目标总数：浏览是本页返回条数上限，搜索是本批计划扫描的 offset 窗口宽度。
    let total_shared = Arc::new(AtomicUsize::new(
        browse_options.as_ref().map_or_else(
            || scan_batch_size.saturating_mul(partitions.len()),
            |options| options.total_target(max_messages, partitions.len()),
        ),
    ));
    tracing::info!(
        "[Stream] topic={}, {} partitions (hint), {} msgs/partition, desc={}, has_filter={}",
        topic,
        partitions.len(),
        max_messages,
        is_desc,
        has_filter
    );

    // start 事件推迟到引擎解析完分区后发送（has_filter 提示前端进度按不确定模式展示）
    let start_tx = sse_tx.clone();
    let total_for_cb = total_shared.clone();
    let browse_for_callback = browse_options.clone();
    let on_partitions_resolved = Box::new(move |partition_count: usize| {
        let total_target = browse_for_callback.as_ref().map_or_else(
            || scan_batch_size.saturating_mul(partition_count),
            |options| options.total_target(max_messages, partition_count),
        );
        total_for_cb.store(total_target, Ordering::Relaxed);
        let _ = start_tx.try_send(StreamEvent::new(
            "start",
            serde_json::json!({
                "partitions": partition_count,
                "total_target": total_target,
                "scan_target": if search_mode { Some(total_target) } else { None },
                "search_mode": search_mode,
                "browse_mode": browse_mode,
                "has_filter": has_filter,
            }),
        ));
    });
    let progress_tx = sse_tx.clone();
    let progress_callback = Box::new(move |progress: SearchProgress| {
        if let Ok(data) = serde_json::to_value(progress) {
            let _ = progress_tx.try_send(StreamEvent::new("progress", data));
        }
    });
    let on_browse_page_start: Option<Box<dyn FnOnce(MessageBrowseCursor) + Send>> =
        browse_mode.then(|| {
            let tx = sse_tx.clone();
            Box::new(move |cursor: MessageBrowseCursor| {
                let _ = tx.try_send(StreamEvent::new(
                    "browse_page_start",
                    serde_json::json!({"cursor": cursor}),
                ));
            }) as Box<dyn FnOnce(MessageBrowseCursor) + Send>
        });

    let params = QueryParams {
        brokers: brokers.to_string(),
        topic: topic.to_string(),
        partitions,
        // 用户指定 offset 仅在单分区查询时生效（与原行为一致）
        offset: if partition.is_some() { offset } else { None },
        max_messages,
        start_time,
        end_time,
        search,
        search_in,
        fetch_mode: fetch_mode.map(|s| s.to_string()),
        is_desc,
        truncate_value: Some(MAX_INLINE_VALUE_BYTES),
        on_partitions_resolved: Some(on_partitions_resolved),
        streaming_unordered: true,
        search_options,
        browse_options,
        on_browse_page_start,
        progress_callback: Some(progress_callback),
        prepared_browse: None,
    };

    let cancel = cancel_token.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        let mut batcher = StreamBatcher {
            tx: sse_tx,
            cancel: cancel.clone(),
            batch: Vec::with_capacity(STREAM_INITIAL_BATCH_SIZE),
            first_batch: true,
            batch_bytes: 0,
            sent: 0,
            total: total_shared,
            schema: schema_info,
        };
        let result = run_message_query(params, cancel, |msg| batcher.emit(msg));
        let flush_result = batcher.flush();
        match result {
            Ok(mut outcome) => {
                if matches!(flush_result, Emit::Stop) {
                    if let Some(browse) = outcome.browse.as_mut() {
                        browse.page_complete = false;
                        browse.complete = false;
                        browse.has_more = true;
                        browse.next_cursor = None;
                        browse.stop_reason = "client_closed";
                    }
                }
                Ok(outcome)
            }
            Err(error) => Err(error),
        }
    })
    .await
    .map_err(|e| AppError::Internal(format!("Query task join error: {}", e)))??;

    tracing::info!(
        "[Stream] completed: sent {} in {:?}",
        outcome.sent,
        query_start.elapsed()
    );
    Ok(outcome)
}

/// 使用临时 consumer 获取消息（支持过滤）：与流式路径共用同一查询引擎，仅 sink 不同
async fn fetch_messages_with_temp_consumer(
    brokers: &str,
    topic: &str,
    partition: Option<i32>,
    offset: Option<i64>,
    max_messages: usize,
    start_time: Option<i64>,
    end_time: Option<i64>,
    search: Option<String>,
    search_in: Option<String>,
    fetch_mode: Option<&str>,
    sort: Option<&str>,
) -> Result<Vec<crate::kafka::consumer::KafkaMessage>> {
    let query_start = std::time::Instant::now();
    let is_desc = sort == Some("desc") || (sort.is_none() && fetch_mode != Some("oldest"));

    // 单分区查询直接指定；全分区留空由查询 consumer 自己的 metadata 解析
    // （原实现为此单独建一个 consumer：多一次 TCP 连接 + metadata RTT）
    let partitions: Vec<i32> = partition.map_or_else(Vec::new, |p| vec![p]);

    let params = QueryParams {
        brokers: brokers.to_string(),
        topic: topic.to_string(),
        partitions,
        offset: if partition.is_some() { offset } else { None },
        max_messages,
        start_time,
        end_time,
        search,
        search_in,
        fetch_mode: fetch_mode.map(|s| s.to_string()),
        is_desc,
        truncate_value: None, // 导出/非流式保留完整内容
        on_partitions_resolved: None,
        streaming_unordered: false,
        search_options: None,
        browse_options: None,
        on_browse_page_start: None,
        progress_callback: None,
        prepared_browse: None,
    };

    let _query_permit = MESSAGE_QUERY_SEMAPHORE
        .acquire()
        .await
        .map_err(|e| AppError::Internal(format!("Message query semaphore closed: {}", e)))?;
    let messages = tokio::task::spawn_blocking(
        move || -> Result<Vec<crate::kafka::consumer::KafkaMessage>> {
            let mut out: Vec<crate::kafka::consumer::KafkaMessage> =
                Vec::with_capacity(max_messages.min(1024));
            run_message_query(params, CancellationToken::new(), |msg| {
                out.push(msg);
                Emit::Continue
            })?;
            Ok(out)
        },
    )
    .await
    .map_err(|e| AppError::Internal(format!("Query task join error: {}", e)))??;

    tracing::info!(
        "[Query] non-streaming: fetched {} messages in {:?}",
        messages.len(), query_start.elapsed()
    );
    Ok(messages)
}

/// 按 partition+offset 精确获取单条完整消息（用于查看列表中被截断的大消息）
async fn handle_message_get(state: AppState, body: Value) -> Result<Value> {
    let cluster_id = get_string_param(&body, "cluster_id")?;
    let topic = get_string_param(&body, "topic")?;
    let partition = get_optional_i32_param(&body, "partition").unwrap_or(0);
    let offset = get_optional_i64_param(&body, "offset")
        .ok_or_else(|| AppError::BadRequest("Missing or invalid parameter: offset".to_string()))?;

    let config = ensure_cluster_client(&state, &cluster_id).await?;
    let brokers = config.brokers.clone();
    let topic_clone = topic.clone();

    // Schema Registry 配置：与列表路径一致解码 Avro/Protobuf（否则大消息查看显示 base64 原文）
    let schema_info = {
        let pool = state.get_pool();
        let cfg = SchemaRegistryStore::get_config(&pool, &cluster_id).await.ok().flatten();
        if cfg.is_some() {
            SchemaStore::get_latest_schema(&pool, &cluster_id, &topic).await.ok().flatten()
                .map(|s| (s.schema_type, s.schema_json))
        } else {
            None
        }
    };

    tokio::task::spawn_blocking(move || -> Result<Value> {
        use rdkafka::consumer::{BaseConsumer, Consumer, DefaultConsumerContext};
        use rdkafka::{Message, TopicPartitionList};
        use std::time::{Duration, Instant};

        let unique_suffix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let group_id = format!("kafka-mgr-get-{}-{}", std::process::id(), unique_suffix);
        let cfg = build_query_consumer_config(&brokers, &group_id, false);
        let consumer: BaseConsumer<DefaultConsumerContext> = cfg.create()?;
        let mut tpl = TopicPartitionList::new();
        tpl.add_partition_offset(&topic_clone, partition, rdkafka::Offset::Offset(offset))?;
        consumer.assign(&tpl)?;

        // 必须超过 socket.timeout.ms=60s 内一次 Fetch 的最坏响应时间的一半以上，
        // 慢 broker 首次 Fetch（含连接+metadata+拉取）可能远超原 15s，会误报 not found
        let deadline = Instant::now() + Duration::from_secs(45);
        loop {
            if Instant::now() >= deadline {
                return Err(AppError::NotFound(format!(
                    "message at {}[{}]@{} not found (timeout)", topic_clone, partition, offset
                )));
            }
            match consumer.poll(Duration::from_millis(500)) {
                Some(Ok(msg)) => {
                    if msg.offset() == offset {
                        let (key, _) = convert_payload(msg.key(), None);
                        let (mut value, _) = convert_payload(msg.payload(), None);
                        if let (Some((ref ty, ref js)), Some(v)) = (&schema_info, &value) {
                            if let Some(decoded) = try_decode_schema_value(ty, js, v) {
                                value = Some(decoded);
                            }
                        }
                        return Ok(serde_json::json!({
                            "partition": msg.partition(),
                            "offset": msg.offset(),
                            "key": key,
                            "value": value,
                            "timestamp": msg.timestamp().to_millis(),
                        }));
                    }
                    if msg.offset() > offset {
                        return Err(AppError::NotFound(format!(
                            "message at {}[{}]@{} not found", topic_clone, partition, offset
                        )));
                    }
                }
                Some(Err(rdkafka::error::KafkaError::PartitionEOF(_))) => {
                    return Err(AppError::NotFound(format!(
                        "message at {}[{}]@{} not found (end of partition)", topic_clone, partition, offset
                    )));
                }
                Some(Err(e)) => return Err(AppError::Kafka(e)),
                None => {}
            }
        }
    })
    .await
    .map_err(|e| AppError::Internal(format!("Join error: {}", e)))?
}

/// 时间范围信息
#[derive(Debug, Clone)]
struct TimeRangeInfo {
    /// 时间范围起始 offset（对应 start_time）
    start_offset: i64,
    /// 时间范围结束 offset（对应 end_time，如果未指定则为 high watermark - 1）
    end_offset: i64,
    /// 分区的 low watermark
    low_watermark: i64,
    /// 分区的 high watermark
    high_watermark: i64,
}

/// 用查询 consumer 自身的 metadata 解析分区列表（带重试）
/// 原实现为此单独建一个 consumer：多一次 TCP 连接 + metadata RTT，且配置不统一。
/// 慢集群下 5s 超时曾导致退化为只查 partition 0，静默丢失其他分区的数据
fn resolve_partitions(consumer: &QueryConsumer, topic: &str) -> Result<Vec<i32>> {
    use rdkafka::consumer::Consumer;
    use std::time::Duration;

    let mut last_err: Option<String> = None;
    for attempt in 1..=3 {
        match consumer.fetch_metadata(Some(topic), Duration::from_secs(10)) {
            Ok(metadata) => {
                let partitions: Vec<i32> = metadata.topics().first()
                    .map(|t| t.partitions().iter().map(|p| p.id()).collect())
                    .unwrap_or_default();
                if !partitions.is_empty() {
                    return Ok(partitions);
                }
                last_err = Some(format!("topic {} not found in metadata", topic));
                tracing::warn!("[resolve_partitions] attempt {}/3: topic {} not found in metadata", attempt, topic);
            }
            Err(e) => {
                tracing::warn!("[resolve_partitions] attempt {}/3 failed for topic {}: {}", attempt, topic, e);
                last_err = Some(e.to_string());
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }

    Err(AppError::Internal(format!(
        "Failed to fetch metadata for topic {}: {}",
        topic,
        last_err.unwrap_or_else(|| "unknown error".to_string())
    )))
}

/// 批量获取所有分区的 (low, high) watermark：两次 RPC 覆盖全部分区
///
/// 原理：librdkafka 的 offsets_for_times 把 offset 字段原样写入 ListOffsets 请求的
/// Time 字段（按 leader 分组并行发送），协议上 -1(End)=log end offset=high watermark，
/// -2(Beginning)=log start offset=low watermark。响应 offset 均 >= 0，不与哨兵值冲突。
/// 原实现每分区一次串行 fetch_watermarks RPC（10s 超时×3 重试），
/// 慢链路（200ms RTT）30 分区 ≈ 6s 纯 setup；批量后 ≈ 2×RTT。
/// 批量未拿到的分区回退串行 fetch_watermarks_with_retry（通常为零或个别分区）
fn fetch_watermarks_batch(
    consumer: &QueryConsumer,
    topic: &str,
    partitions: &[i32],
) -> Result<HashMap<i32, (i64, i64)>> {
    use rdkafka::consumer::Consumer;
    use rdkafka::TopicPartitionList;
    use std::time::Duration;

    // 批量查询一类 watermark；返回成功拿到 (无分区级错误 且 offset >= 0) 的分区
    let query_batch = |offset: rdkafka::Offset, label: &str| -> HashMap<i32, i64> {
        let mut tpl = TopicPartitionList::new();
        for &p in partitions {
            if let Err(e) = tpl.add_partition_offset(topic, p, offset) {
                tracing::warn!("[watermarks] add {}[{}] to batch failed: {}", topic, p, e);
            }
        }
        let mut map = HashMap::with_capacity(partitions.len());
        // 30s 超时 + 重试：慢 broker 需容忍；只读幂等，整批重试即可
        for attempt in 1..=2 {
            match consumer.offsets_for_times(tpl.clone(), Duration::from_secs(30)) {
                Ok(r) => {
                    for elem in r.elements_for_topic(topic) {
                        if let (Ok(()), Some(raw)) = (elem.error(), elem.offset().to_raw()) {
                            if raw >= 0 {
                                map.insert(elem.partition(), raw);
                            }
                        }
                    }
                    if map.len() == partitions.len() {
                        break;
                    }
                    tracing::warn!(
                        "[watermarks] batch {} attempt {}/2: got {}/{} partitions",
                        label, attempt, map.len(), partitions.len()
                    );
                }
                Err(e) => {
                    tracing::warn!("[watermarks] batch {} attempt {}/2 failed: {}", label, attempt, e);
                }
            }
        }
        map
    };

    let mut highs = query_batch(rdkafka::Offset::End, "high");
    let mut lows = query_batch(rdkafka::Offset::Beginning, "low");

    // 批量缺失的分区回退串行查询（与原实现同严格度：单个分区彻底失败则整个查询报错，
    // 宁可报错也不静默跳过分区返回不完整数据）
    let mut result = HashMap::with_capacity(partitions.len());
    for &p in partitions {
        let (low, high) = match (lows.remove(&p), highs.remove(&p)) {
            (Some(low), Some(high)) => (low, high),
            _ => fetch_watermarks_with_retry(consumer, topic, p).map_err(|e| {
                AppError::Internal(format!("fetch_watermarks failed for {}[{}]: {}", topic, p, e))
            })?,
        };
        result.insert(p, (low, high));
    }
    Ok(result)
}

/// 获取分区 watermark（带重试）
/// 慢集群下单次 5s 超时会被误判为 (0,0) 空分区，导致整个分区被跳过
fn fetch_watermarks_with_retry(
    consumer: &QueryConsumer,
    topic: &str,
    partition: i32,
) -> std::result::Result<(i64, i64), rdkafka::error::KafkaError> {
    use rdkafka::consumer::Consumer;
    use std::time::Duration;

    let mut last_err = None;
    for attempt in 1..=3 {
        match consumer.fetch_watermarks(topic, partition, Duration::from_secs(10)) {
            Ok(wm) => return Ok(wm),
            Err(e) => {
                tracing::warn!("[fetch_watermarks] attempt {}/3 failed for {}[{}]: {}", attempt, topic, partition, e);
                last_err = Some(e);
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    Err(last_err.expect("retry loop ran at least once"))
}



async fn handle_message_send(state: AppState, body: Value) -> Result<Value> {
    let cluster_id = get_string_param(&body, "cluster_id")?;
    let topic = get_string_param(&body, "topic")?;
    let key = get_optional_string_param(&body, "key");
    let mut value = get_long_string_param(&body, "value")?;
    let partition = get_optional_i32_param(&body, "partition");
    let headers = get_hashmap_param(&body, "headers");

    // 检查是否有 Schema Registry 配置，尝试自动序列化消息
    let pool = state.get_pool();
    if let Ok(_config) = SchemaRegistryStore::get_config(&pool, &cluster_id).await {
        if let Some(schema) = SchemaStore::get_latest_schema(&pool, &cluster_id, &topic).await.ok().flatten() {
            // 根据 schema 类型进行编码
            match schema.schema_type.as_str() {
                "AVRO" => {
                    if let Ok(json_value) = serde_json::from_str::<serde_json::Value>(&value) {
                        match AvroCodec::encode(&schema.schema_json, &json_value) {
                            Ok(encoded_bytes) => {
                                // 使用 base64 编码二进制数据
                                value = base64::engine::general_purpose::STANDARD.encode(&encoded_bytes);
                                tracing::info!("Message encoded with Avro schema for topic: {}", topic);
                            }
                            Err(e) => {
                                tracing::warn!("Failed to encode message with Avro: {}", e);
                                // 编码失败时保持原始值
                            }
                        }
                    }
                }
                "PROTOBUF" => {
                    if let Ok(json_value) = serde_json::from_str::<serde_json::Value>(&value) {
                        // 尝试从 schema_json 中提取 descriptor 信息
                        // 这里假设 schema_json 包含必要的 protobuf 描述符
                        match ProtobufCodec::encode_simple(&schema.schema_json, &json_value) {
                            Ok(encoded_bytes) => {
                                value = base64::engine::general_purpose::STANDARD.encode(&encoded_bytes);
                                tracing::info!("Message encoded with Protobuf schema for topic: {}", topic);
                            }
                            Err(e) => {
                                tracing::warn!("Failed to encode message with Protobuf: {}", e);
                            }
                        }
                    }
                }
                "JSON" => {
                    // JSON Schema 不需要编码，保持原样
                }
                _ => {}
            }
        }
    }

    let clients = state.get_clients();
    let producer = clients
        .get_producer(&cluster_id)
        .ok_or_else(|| AppError::NotConnected(format!("Cluster '{}' is not connected", cluster_id)))?;

    let headers_opt = if headers.is_empty() { None } else { Some(&headers) };
    let (partition_result, offset) = producer
        .send_to_partition(&topic, partition, key.as_deref(), &value, headers_opt)
        .await?;

    // 记录发送消息历史
    let headers_json = if headers.is_empty() {
        None
    } else {
        serde_json::to_string(&headers).ok()
    };
    let _ = record_sent_message(
        &state.db,
        &cluster_id,
        &topic,
        partition_result,
        key.as_deref(),
        &value,
        headers_json.as_deref(),
        Some(offset),
    ).await;

    Ok(serde_json::json!({
        "partition": partition_result,
        "offset": offset,
    }))
}

async fn handle_message_export(state: AppState, body: Value) -> Result<Value> {
    let cluster_id = get_string_param(&body, "cluster_id")?;
    let topic = get_string_param(&body, "topic")?;
    let partition = get_optional_i32_param(&body, "partition");
    let offset = get_optional_i64_param(&body, "offset");
    let max_messages = get_optional_i64_param(&body, "max_messages").map(|v| v as usize);
    let start_time = get_optional_i64_param(&body, "start_time");
    let end_time = get_optional_i64_param(&body, "end_time");
    let search = get_optional_string_param(&body, "search");
    let search_in = get_optional_string_param(&body, "search_in");
    let fetch_mode = get_optional_string_param(&body, "fetchMode");

    // 首先确保集群客户端已创建（如果未创建则自动创建）
    let config = ensure_cluster_client(&state, &cluster_id).await?;

    let max_msgs = max_messages.unwrap_or(1000);

    // 使用临时 consumer 获取消息（避免连接池状态问题）
    let messages = fetch_messages_with_temp_consumer(
        &config.brokers,
        &topic,
        partition,
        offset,
        max_msgs,
        start_time,
        end_time,
        search,
        search_in,
        fetch_mode.as_deref(),
        Some("asc"), // 导出默认按升序
    )
    .await?;

    let records: Vec<Value> = messages
        .into_iter()
        .map(|msg| {
            serde_json::json!({
                "partition": msg.partition,
                "offset": msg.offset,
                "key": msg.key,
                "value": msg.value,
                "timestamp": msg.timestamp,
            })
        })
        .collect();

    Ok(serde_json::json!({
        "topic": topic,
        "format": "json",
        "messages": records,
        "count": records.len(),
    }))
}

// ==================== Cluster Connection ====================

async fn handle_connection_list(state: AppState) -> Result<Value> {
    let statuses = state.pools.get_all_connections_status().await;

    let connections: Vec<Value> = statuses
        .into_iter()
        .map(|(cluster_id, status)| {
            let (status_str, error_message) = match status {
                crate::pool::ConnectionStatus::Connected => {
                    ("connected".to_string(), None::<String>)
                }
                crate::pool::ConnectionStatus::Disconnected => {
                    ("disconnected".to_string(), None)
                }
                crate::pool::ConnectionStatus::Error(msg) => ("error".to_string(), Some(msg)),
            };

            serde_json::json!({
                "cluster_id": cluster_id,
                "status": status_str,
                "error_message": error_message,
            })
        })
        .collect();

    Ok(serde_json::json!({ "connections": connections }))
}

async fn handle_connection_get(state: AppState, body: Value) -> Result<Value> {
    let cluster_id = get_string_param(&body, "cluster_id")?;
    let status = state.pools.check_connection(&cluster_id).await;

    match status {
        Some(conn_status) => {
            let (status_str, error_message) = match conn_status {
                crate::pool::ConnectionStatus::Connected => {
                    ("connected".to_string(), None::<String>)
                }
                crate::pool::ConnectionStatus::Disconnected => {
                    ("disconnected".to_string(), None)
                }
                crate::pool::ConnectionStatus::Error(msg) => ("error".to_string(), Some(msg)),
            };

            Ok(serde_json::json!({
                "cluster_id": cluster_id,
                "status": status_str,
                "error_message": error_message,
            }))
        }
        None => Err(AppError::NotConnected(format!("Cluster '{}' is not connected", cluster_id))),
    }
}

async fn handle_connection_disconnect(state: AppState, body: Value) -> Result<Value> {
    let cluster_id = get_string_param(&body, "cluster_id")?;

    // Disconnect from pool
    state.pools.disconnect(&cluster_id).await?;

    // Remove from Kafka clients
    let current_clients = state.get_clients();
    let new_clients = current_clients.without_cluster(&cluster_id);
    state.set_clients(new_clients.into());

    tracing::info!("Disconnected cluster: {}", cluster_id);

    Ok(serde_json::json!({
        "success": true,
        "message": format!("Cluster '{}' disconnected successfully", cluster_id),
    }))
}

async fn handle_connection_reconnect(state: AppState, body: Value) -> Result<Value> {
    let cluster_name = get_string_param(&body, "cluster_name")?;

    // Get cluster config from database
    let cluster = ClusterStore::get_by_name(state.db.inner(), &cluster_name)
        .await?
        .ok_or_else(|| {
            AppError::NotConnected(format!("Cluster '{}' is not connected", cluster_name))
        })?;

    let config = crate::config::KafkaConfig {
        brokers: cluster.brokers,
        request_timeout_ms: cluster.request_timeout_ms as u32,
        operation_timeout_ms: cluster.operation_timeout_ms as u32,
    };

    // Reconnect pool
    state
        .pools
        .reconnect(&cluster.name, &config, &state.config.pool)
        .await?;

    // Update Kafka clients
    let current_clients = state.get_clients();
    let new_clients = current_clients.with_added_cluster(&cluster.name, &config)?;
    state.set_clients(new_clients.into());

    tracing::info!("Reconnected cluster: {}", cluster_name);

    Ok(serde_json::json!({
        "success": true,
        "message": format!("Cluster '{}' reconnected successfully", cluster_name),
    }))
}

async fn handle_connection_health_check(state: AppState, body: Value) -> Result<Value> {
    let cluster_id = get_string_param(&body, "cluster_id")?;

    // 轻量级健康检查：只检查内存中的连接池状态，不实际连接 Kafka
    // 避免在页面加载时触发重型 Kafka 元数据获取操作
    let statuses = state.pools.get_all_connections_status().await;

    match statuses.into_iter().find(|(id, _)| id == &cluster_id) {
        Some((_, conn_status)) => {
            let (healthy, status_str, error_message) = match conn_status {
                crate::pool::ConnectionStatus::Connected => {
                    (true, "connected".to_string(), None::<String>)
                }
                crate::pool::ConnectionStatus::Disconnected => {
                    (false, "disconnected".to_string(), None)
                }
                crate::pool::ConnectionStatus::Error(msg) => {
                    (false, "error".to_string(), Some(msg))
                }
            };

            Ok(serde_json::json!({
                "cluster_id": cluster_id,
                "healthy": healthy,
                "status": status_str,
                "error_message": error_message,
            }))
        }
        None => {
            // 连接池中不存在，尝试自动重连 2 次
            let max_retries = 2;
            let mut last_error: Option<String> = None;

            for attempt in 1..=max_retries {
                tracing::warn!(
                    "[HealthCheck] Cluster '{}' not found in connection pool, attempting reconnect {}/{}",
                    cluster_id,
                    attempt,
                    max_retries
                );

                // 尝试从数据库获取集群配置并重新建立连接
                match ClusterStore::get_by_name(state.db.inner(), &cluster_id).await {
                    Ok(Some(cluster)) => {
                        let config = crate::config::KafkaConfig {
                            brokers: cluster.brokers,
                            request_timeout_ms: cluster.request_timeout_ms as u32,
                            operation_timeout_ms: cluster.operation_timeout_ms as u32,
                        };

                        // 尝试重新添加集群到连接池
                        match state.pools.add_cluster(&cluster_id, &config, &state.config.pool).await {
                            Ok(_) => {
                                tracing::info!("[HealthCheck] Cluster '{}' reconnected successfully on attempt {}", cluster_id, attempt);
                                // 重连成功，返回连接状态（需要等待连接建立）
                                tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
                                return Ok(serde_json::json!({
                                    "cluster_id": cluster_id,
                                    "healthy": true,
                                    "status": "reconnected",
                                    "error_message": None::<String>,
                                    "reconnected": true,
                                    "attempt": attempt,
                                }));
                            }
                            Err(e) => {
                                tracing::warn!("[HealthCheck] Failed to reconnect cluster '{}' on attempt {}: {}", cluster_id, attempt, e);
                                last_error = Some(format!("Reconnect attempt {} failed: {}", attempt, e));
                            }
                        }
                    }
                    Ok(None) => {
                        tracing::error!("[HealthCheck] Cluster '{}' not found in database", cluster_id);
                        last_error = Some(format!("Cluster '{}' not found in database", cluster_id));
                        break; // 数据库中不存在，不再重试
                    }
                    Err(e) => {
                        tracing::error!("[HealthCheck] Failed to get cluster '{}' from database: {}", cluster_id, e);
                        last_error = Some(format!("Failed to get cluster config: {}", e));
                    }
                }

                // 如果不是最后一次尝试，等待一段时间后继续
                if attempt < max_retries {
                    tokio::time::sleep(tokio::time::Duration::from_millis(1000)).await;
                }
            }

            // 所有重连尝试都失败，返回错误状态
            Ok(serde_json::json!({
                "cluster_id": cluster_id,
                "healthy": false,
                "status": "not_found",
                "error_message": last_error.or_else(|| Some("Cluster not found in connection pool".to_string())),
                "reconnect_attempts": max_retries,
            }))
        }
    }
}

async fn handle_connection_metrics(state: AppState, body: Value) -> Result<Value> {
    let cluster_id = get_string_param(&body, "cluster_id")?;

    // Get pool status
    let consumer_pool_status = state
        .pools
        .get_consumer_pool(&cluster_id)
        .await
        .map(|pool| (pool.status().size, pool.status().available));
    let producer_pool_status = state
        .pools
        .get_producer_pool(&cluster_id)
        .await
        .map(|pool| (pool.status().size, pool.status().available));

    // 如果连接池中不存在，尝试从数据库获取集群配置并建立临时连接
    if consumer_pool_status.is_none() && producer_pool_status.is_none() {
        let cluster = ClusterStore::get_by_name(state.db.inner(), &cluster_id)
            .await?
            .ok_or_else(|| AppError::NotConnected(format!("Cluster '{}' is not connected", cluster_id)))?;

        let config = crate::config::KafkaConfig {
            brokers: cluster.brokers,
            request_timeout_ms: cluster.request_timeout_ms as u32,
            operation_timeout_ms: cluster.operation_timeout_ms as u32,
        };

        // 临时建立连接
        let _ = state.pools.add_cluster(&cluster_id, &config, &state.config.pool).await;
    }

    // 重新获取连接池状态
    let consumer_pool_status = state
        .pools
        .get_consumer_pool(&cluster_id)
        .await
        .map(|pool| (pool.status().size, pool.status().available));
    let producer_pool_status = state
        .pools
        .get_producer_pool(&cluster_id)
        .await
        .map(|pool| (pool.status().size, pool.status().available));

    let (consumer_pool_size, consumer_pool_available) = consumer_pool_status.unwrap_or((0, 0));
    let (producer_pool_size, producer_pool_available) = producer_pool_status.unwrap_or((0, 0));

    Ok(serde_json::json!({
        "cluster_id": cluster_id,
        "consumer_pool_size": consumer_pool_size,
        "producer_pool_size": producer_pool_size,
        "consumer_pool_available": consumer_pool_available,
        "producer_pool_available": producer_pool_available,
    }))
}

async fn handle_connection_batch_disconnect(state: AppState, body: Value) -> Result<Value> {
    let cluster_names = get_string_array_param(&body, "cluster_names");
    let mut results = Vec::with_capacity(cluster_names.len());
    let mut successful = 0;

    for cluster_name in &cluster_names {
        match state.pools.disconnect(cluster_name).await {
            Ok(_) => {
                // Remove from Kafka clients
                let current_clients = state.get_clients();
                let new_clients = current_clients.without_cluster(cluster_name);
                state.set_clients(new_clients.into());

                results.push(serde_json::json!({
                    "cluster_name": cluster_name,
                    "success": true,
                    "message": "Disconnected successfully"
                }));
                successful += 1;
            }
            Err(e) => {
                results.push(serde_json::json!({
                    "cluster_name": cluster_name,
                    "success": false,
                    "message": e.to_string()
                }));
            }
        }
    }

    Ok(serde_json::json!({
        "total": cluster_names.len(),
        "successful": successful,
        "failed": cluster_names.len() - successful,
        "results": results,
    }))
}

async fn handle_connection_batch_reconnect(state: AppState, body: Value) -> Result<Value> {
    let cluster_names = get_string_array_param(&body, "cluster_names");
    let mut results = Vec::with_capacity(cluster_names.len());

    for cluster_name in &cluster_names {
        // Get cluster config from database
        match ClusterStore::get_by_name(state.db.inner(), cluster_name).await {
            Ok(Some(cluster)) => {
                let config = crate::config::KafkaConfig {
                    brokers: cluster.brokers,
                    request_timeout_ms: cluster.request_timeout_ms as u32,
                    operation_timeout_ms: cluster.operation_timeout_ms as u32,
                };

                // Reconnect pool
                match state
                    .pools
                    .reconnect(cluster_name, &config, &state.config.pool)
                    .await
                {
                    Ok(_) => {
                        // Update Kafka clients
                        let current_clients = state.get_clients();
                        match current_clients.with_added_cluster(cluster_name, &config) {
                            Ok(new_clients) => {
                                state.set_clients(new_clients.into());
                                results.push(serde_json::json!({
                                    "cluster_name": cluster_name,
                                    "success": true,
                                    "message": "Reconnected successfully"
                                }));
                            }
                            Err(e) => {
                                results.push(serde_json::json!({
                                    "cluster_name": cluster_name,
                                    "success": false,
                                    "message": format!("Failed to update client: {}", e)
                                }));
                            }
                        }
                    }
                    Err(e) => {
                        results.push(serde_json::json!({
                            "cluster_name": cluster_name,
                            "success": false,
                            "message": format!("Reconnect failed: {}", e)
                        }));
                    }
                }
            }
            Ok(None) => {
                results.push(serde_json::json!({
                    "cluster_name": cluster_name,
                    "success": false,
                    "message": "Cluster is not connected"
                }));
            }
            Err(e) => {
                results.push(serde_json::json!({
                    "cluster_name": cluster_name,
                    "success": false,
                    "message": format!("Database error: {}", e)
                }));
            }
        }
    }

    let successful = results.iter().filter(|r| r.get("success").and_then(|v| v.as_bool()).unwrap_or(false)).count();

    Ok(serde_json::json!({
        "total": cluster_names.len(),
        "successful": successful,
        "failed": cluster_names.len() - successful,
        "results": results,
    }))
}

// ==================== Settings ====================

async fn handle_settings_get(state: AppState, body: Value) -> Result<Value> {
    let keys = get_string_array_param(&body, "keys");

    let settings = if keys.is_empty() {
        // Get all settings
        let all: Vec<(String, String)> = sqlx::query_as(
            "SELECT key, value FROM user_settings ORDER BY key"
        )
        .fetch_all(state.db.inner())
        .await?;
        all.into_iter()
            .map(|(k, v)| serde_json::json!({ "key": k, "value": v }))
            .collect()
    } else {
        // Get specified settings
        let mut result = Vec::with_capacity(keys.len());
        for key in keys {
            if let Some(value) = SettingStore::get(state.db.inner(), &key).await? {
                result.push(serde_json::json!({ "key": key, "value": value }));
            }
        }
        result
    };

    Ok(serde_json::json!({ "settings": settings }))
}

async fn handle_settings_update(state: AppState, body: Value) -> Result<Value> {
    let key = get_string_param(&body, "key")?;
    let value = body.get("value").and_then(|v| v.as_str()).unwrap_or("").to_string();

    SettingStore::set(state.db.inner(), &key, &value).await?;

    Ok(serde_json::json!({
        "key": key,
        "value": value,
    }))
}

// ==================== Settings Import/Export ====================

async fn handle_settings_export(state: AppState) -> Result<Value> {
    let data = crate::api_import_export::export_data(&state).await?;
    Ok(serde_json::to_value(&data)?)
}

async fn handle_settings_import(state: AppState, body: Value) -> Result<Value> {
    let req: ImportDataRequest = serde_json::from_value(body)?;
    crate::api_import_export::import_data(state, req).await
}

// ==================== JSON Highlight Templates ====================

use crate::db::json_highlight::JsonHighlightTemplate;

async fn handle_json_highlight_list(state: AppState) -> Result<Value> {
    let templates: Vec<Value> = JsonHighlightTemplate::get_all_templates(state.db.inner())
        .await?
        .into_iter()
        .map(|t| {
            serde_json::json!({
                "id": t.id,
                "name": t.name,
                "description": t.description,
                "is_builtin": t.is_builtin,
                "style_json": t.style_json,
                "created_at": t.created_at,
                "updated_at": t.updated_at,
            })
        })
        .collect();

    Ok(serde_json::json!({ "templates": templates }))
}

async fn handle_json_highlight_get_current(state: AppState) -> Result<Value> {
    let name = SettingStore::get(state.db.inner(), "ui.json_highlight_template")
        .await?
        .unwrap_or_else(|| "default".to_string());

    Ok(serde_json::json!({ "name": name }))
}

async fn handle_json_highlight_set_current(state: AppState, body: Value) -> Result<Value> {
    let name = get_string_param(&body, "name")?;

    SettingStore::set(state.db.inner(), "ui.json_highlight_template", &name).await?;

    Ok(serde_json::json!({ "name": name }))
}

async fn handle_json_highlight_create(state: AppState, body: Value) -> Result<Value> {
    let name = get_string_param(&body, "name")?;
    let description = get_string_param(&body, "description")?;
    let style_json = get_long_string_param(&body, "style_json")?;

    // 验证 style_json 是否是有效的 JSON 并包含所有必需字段
    if let Err(e) = JsonHighlightTemplate::validate_style_json(&style_json) {
        return Err(AppError::BadRequest(format!("模板样式验证失败：{}", e)));
    }

    // 检查是否已存在同名模板
    let templates = JsonHighlightTemplate::get_all_templates(state.db.inner()).await?;
    if templates.iter().any(|t| t.name == name) {
        return Err(AppError::BadRequest(format!("模板名称 '{}' 已存在，请使用其他名称", name)));
    }

    let id = JsonHighlightTemplate::save_template(
        state.db.inner(),
        &name,
        &description,
        false,
        &style_json,
    )
    .await?;

    Ok(serde_json::json!({ "id": id }))
}

async fn handle_json_highlight_update(state: AppState, body: Value) -> Result<Value> {
    let id = get_i64_param(&body, "id")?;
    let description = get_string_param(&body, "description")?;
    let style_json = get_long_string_param(&body, "style_json")?;

    // Get template info
    let template = JsonHighlightTemplate::get_template_by_id(state.db.inner(), id)
        .await?
        .ok_or_else(|| AppError::NotFound(format!("Template {} not found", id)))?;

    // Cannot update built-in templates
    if template.is_builtin {
        return Err(AppError::BadRequest("Cannot update built-in templates".to_string()));
    }

    // 验证 style_json 是否是有效的 JSON 并包含所有必需字段
    if let Err(e) = JsonHighlightTemplate::validate_style_json(&style_json) {
        return Err(AppError::BadRequest(format!("模板样式验证失败：{}", e)));
    }

    JsonHighlightTemplate::save_template(
        state.db.inner(),
        &template.name,
        &description,
        false,
        &style_json,
    )
    .await?;

    Ok(serde_json::json!({ "success": true }))
}

async fn handle_json_highlight_delete(state: AppState, body: Value) -> Result<Value> {
    let id = get_i64_param(&body, "id")?;

    let deleted = JsonHighlightTemplate::delete_template(state.db.inner(), id).await?;

    if !deleted {
        return Err(AppError::NotFound(
            "Template not found or cannot delete built-in templates".to_string()
        ));
    }

    Ok(serde_json::json!({ "success": true }))
}

// ==================== Topic Template ====================

async fn handle_template_list(state: AppState) -> Result<Value> {
    let store = TopicTemplateStore::new(state.db.inner().clone());
    let templates = store.list().await?;

    let template_list: Vec<Value> = templates
        .into_iter()
        .map(|t| {
            serde_json::json!({
                "id": t.id,
                "name": t.name,
                "description": t.description,
                "num_partitions": t.num_partitions,
                "replication_factor": t.replication_factor,
                "config": t.config_json,
                "created_at": t.created_at,
                "updated_at": t.updated_at,
            })
        })
        .collect();

    Ok(serde_json::json!({ "templates": template_list }))
}

async fn handle_template_get(state: AppState, body: Value) -> Result<Value> {
    let id = get_i64_param(&body, "id")?;

    let store = TopicTemplateStore::new(state.db.inner().clone());
    let template = store
        .get(id)
        .await?
        .ok_or_else(|| AppError::NotFound(format!("Template {} not found", id)))?;

    Ok(serde_json::json!({
        "id": template.id,
        "name": template.name,
        "description": template.description,
        "num_partitions": template.num_partitions,
        "replication_factor": template.replication_factor,
        "config": template.config_json,
        "created_at": template.created_at,
        "updated_at": template.updated_at,
    }))
}

async fn handle_template_create(state: AppState, body: Value) -> Result<Value> {
    let name = get_string_param(&body, "name")?;
    let description = get_optional_string_param(&body, "description");
    let num_partitions = get_optional_i32_param(&body, "num_partitions").unwrap_or(3);
    let replication_factor = get_optional_i32_param(&body, "replication_factor").unwrap_or(1);
    let config = get_hashmap_param(&body, "config");

    let req = CreateTopicTemplateRequest {
        name,
        description,
        num_partitions,
        replication_factor,
        config,
    };

    let store = TopicTemplateStore::new(state.db.inner().clone());
    let id = store.create(&req).await?;

    let template = store
        .get(id)
        .await?
        .ok_or_else(|| AppError::Internal("Failed to get created template".to_string()))?;

    Ok(serde_json::json!({
        "id": template.id,
        "name": template.name,
        "description": template.description,
        "num_partitions": template.num_partitions,
        "replication_factor": template.replication_factor,
        "config": template.config_json,
        "created_at": template.created_at,
        "updated_at": template.updated_at,
    }))
}

async fn handle_template_update(state: AppState, body: Value) -> Result<Value> {
    let id = get_i64_param(&body, "id")?;
    let name = get_optional_string_param(&body, "name");
    let description = get_optional_string_param(&body, "description");
    let num_partitions = get_optional_i32_param(&body, "num_partitions");
    let replication_factor = get_optional_i32_param(&body, "replication_factor");
    let config = if body.get("config").is_some() {
        Some(get_hashmap_param(&body, "config"))
    } else {
        None
    };

    let req = UpdateTopicTemplateRequest {
        name,
        description,
        num_partitions,
        replication_factor,
        config,
    };

    let store = TopicTemplateStore::new(state.db.inner().clone());
    store.update(id, &req).await?;

    Ok(serde_json::json!({ "success": true }))
}

async fn handle_template_delete(state: AppState, body: Value) -> Result<Value> {
    let id = get_i64_param(&body, "id")?;

    let store = TopicTemplateStore::new(state.db.inner().clone());
    let deleted = store.delete(id).await?;

    if !deleted {
        return Err(AppError::NotFound(format!("Template {} not found", id)));
    }

    Ok(serde_json::json!({ "success": true }))
}

async fn handle_template_presets() -> Result<Value> {
    use crate::db::topic_template::preset_templates::get_preset_templates;

    let presets = get_preset_templates();

    let preset_list: Vec<Value> = presets
        .into_iter()
        .map(|p| {
            serde_json::json!({
                "name": p.name,
                "description": p.description,
                "num_partitions": p.num_partitions,
                "replication_factor": p.replication_factor,
                "config": p.config,
            })
        })
        .collect();

    Ok(serde_json::json!({ "presets": preset_list }))
}

async fn handle_template_create_topic(state: AppState, body: Value) -> Result<Value> {
    let cluster_id = get_string_param(&body, "cluster_id")?;
    let topic_name = get_string_param(&body, "topic_name")?;
    let template_id = get_optional_i64_param(&body, "template_id");
    let template_name = get_optional_string_param(&body, "template_name");
    let override_config = if body.get("override_config").is_some() {
        Some(get_hashmap_param(&body, "override_config"))
    } else {
        None
    };

    let clients = state.get_clients();
    let admin = clients
        .get_admin(&cluster_id)
        .ok_or_else(|| AppError::NotConnected(format!("Cluster '{}' is not connected", cluster_id)))?;

    let store = TopicTemplateStore::new(state.db.inner().clone());

    // Get template
    let template = if let Some(id) = template_id {
        store.get(id).await?
    } else if let Some(name) = &template_name {
        store.get_by_name(&name).await?
    } else {
        // Default to default template
        store.get_by_name("default").await?
    }
    .ok_or_else(|| AppError::NotFound("Template not found".to_string()))?;

    // Merge config
    let mut final_config: HashMap<String, String> =
        serde_json::from_str(&template.config_json).unwrap_or_default();
    if let Some(override_config) = override_config {
        for (key, value) in override_config {
            final_config.insert(key, value);
        }
    }

    // Create topic
    admin
        .create_topic(
            &topic_name,
            template.num_partitions,
            template.replication_factor,
            final_config,
        )
        .await?;

    Ok(serde_json::json!({
        "success": true,
        "topic": topic_name,
        "template": template.name,
        "num_partitions": template.num_partitions,
        "replication_factor": template.replication_factor,
    }))
}

// ==================== Additional Topic Handlers ====================

async fn handle_topic_saved(state: AppState, body: Value) -> Result<Value> {
    use crate::db::topic::TopicStore;

    let cluster_id = get_string_param(&body, "cluster_id")?;

    let topics = TopicStore::list_by_cluster(state.db.inner(), &cluster_id).await?;
    let topic_names: Vec<String> = topics.into_iter().map(|t| t.topic_name).collect();

    Ok(serde_json::json!({ "topics": topic_names }))
}

// ==================== Favorite ====================

async fn handle_favorite_group_list(state: AppState) -> Result<Value> {
    let groups = get_all_groups_with_count(&state.db).await?;
    Ok(serde_json::json!(groups))
}

async fn handle_favorite_group_create(state: AppState, body: Value) -> Result<Value> {
    let name = get_string_param(&body, "name")?;
    let description = get_optional_string_param(&body, "description");
    let sort_order = get_optional_i64_param(&body, "sort_order").map(|v| v as i32);

    let req = CreateGroupRequest {
        name,
        description,
        sort_order,
    };

    let group = create_group(&state.db, &req).await?;
    Ok(serde_json::json!(group))
}

async fn handle_favorite_group_get(state: AppState, body: Value) -> Result<Value> {
    let id = get_i64_param(&body, "id")?;

    let group = get_group_by_id(&state.db, id).await?;
    match group {
        Some(g) => Ok(serde_json::json!(g)),
        None => Err(AppError::NotFound(format!("Group {} not found", id))),
    }
}

async fn handle_favorite_group_update(state: AppState, body: Value) -> Result<Value> {
    let id = get_i64_param(&body, "id")?;
    let name = get_optional_string_param(&body, "name");
    let description = get_optional_string_param(&body, "description");
    let sort_order = get_optional_i64_param(&body, "sort_order").map(|v| v as i32);

    let req = UpdateGroupRequest {
        name,
        description,
        sort_order,
    };

    let group = update_group(&state.db, id, &req).await?;
    match group {
        Some(g) => Ok(serde_json::json!(g)),
        None => Err(AppError::NotFound(format!("Group {} not found", id))),
    }
}

async fn handle_favorite_group_delete(state: AppState, body: Value) -> Result<Value> {
    let id = get_i64_param(&body, "id")?;

    let deleted = delete_group(&state.db, id).await?;
    if deleted {
        Ok(serde_json::json!({ "message": "Group deleted successfully" }))
    } else {
        Err(AppError::NotFound(format!("Group {} not found", id)))
    }
}

async fn handle_favorite_list(state: AppState) -> Result<Value> {
    let favorites = get_all_favorites_with_groups(&state.db).await?;
    Ok(serde_json::json!(favorites))
}

async fn handle_favorite_create(state: AppState, body: Value) -> Result<Value> {
    let group_id = get_i64_param(&body, "group_id")?;
    let cluster_id = get_string_param(&body, "cluster_id")?;
    let topic_name = get_string_param(&body, "topic_name")?;
    let description = get_optional_string_param(&body, "description");
    let sort_order = get_optional_i64_param(&body, "sort_order").map(|v| v as i32);

    let req = CreateFavoriteRequest {
        group_id,
        cluster_id,
        topic_name,
        description,
        sort_order,
    };

    let item = create_favorite(&state.db, &req).await?;
    Ok(serde_json::json!(item))
}

async fn handle_favorite_get(state: AppState, body: Value) -> Result<Value> {
    let id = get_i64_param(&body, "id")?;

    let item = get_favorite_by_id(&state.db, id).await?;
    match item {
        Some(i) => Ok(serde_json::json!(i)),
        None => Err(AppError::NotFound(format!("Favorite {} not found", id))),
    }
}

async fn handle_favorite_update(state: AppState, body: Value) -> Result<Value> {
    let id = get_i64_param(&body, "id")?;
    let group_id = get_optional_i64_param(&body, "group_id");
    let description = get_optional_string_param(&body, "description");
    let sort_order = get_optional_i64_param(&body, "sort_order").map(|v| v as i32);

    let req = UpdateFavoriteRequest {
        group_id,
        description,
        sort_order,
    };

    let item = update_favorite(&state.db, id, &req).await?;
    match item {
        Some(i) => Ok(serde_json::json!(i)),
        None => Err(AppError::NotFound(format!("Favorite {} not found", id))),
    }
}

async fn handle_favorite_delete(state: AppState, body: Value) -> Result<Value> {
    let id = get_i64_param(&body, "id")?;

    let deleted = delete_favorite(&state.db, id).await?;
    if deleted {
        Ok(serde_json::json!({ "message": "Favorite deleted successfully" }))
    } else {
        Err(AppError::NotFound(format!("Favorite {} not found", id)))
    }
}

async fn handle_favorite_check(state: AppState, body: Value) -> Result<Value> {
    let cluster_id = get_string_param(&body, "cluster_id")?;
    let topic_name = get_string_param(&body, "topic_name")?;

    let is_fav = is_topic_favorite(&state.db, &cluster_id, &topic_name).await?;
    Ok(serde_json::json!({ "is_favorite": is_fav }))
}

async fn handle_favorite_delete_by_topic(state: AppState, body: Value) -> Result<Value> {
    let cluster_id = get_string_param(&body, "cluster_id")?;
    let topic_name = get_string_param(&body, "topic_name")?;

    let deleted = delete_favorite_by_topic(&state.db, &cluster_id, &topic_name).await?;
    if deleted {
        Ok(serde_json::json!({ "message": "Favorite deleted successfully" }))
    } else {
        Err(AppError::NotFound("Favorite not found".to_string()))
    }
}

// ==================== Topic History ====================

async fn handle_topic_history_list(state: AppState, body: Value) -> Result<Value> {
    let limit = body.get("limit").and_then(|v| v.as_i64()).unwrap_or(100);
    let offset = body.get("offset").and_then(|v| v.as_i64()).unwrap_or(0);

    let histories = get_history_list(&state.db, Some(limit), Some(offset)).await?;

    let histories_json: Vec<Value> = histories
        .into_iter()
        .map(|h| {
            serde_json::json!({
                "id": h.id,
                "cluster_id": h.cluster_id,
                "topic_name": h.topic_name,
                "viewed_at": h.viewed_at,
            })
        })
        .collect();

    Ok(serde_json::json!({ "histories": histories_json }))
}

async fn handle_topic_history_record(state: AppState, body: Value) -> Result<Value> {
    let cluster_id = get_string_param(&body, "cluster_id")?;
    let topic_name = get_string_param(&body, "topic_name")?;

    let history = record_history(&state.db, &cluster_id, &topic_name).await?;

    Ok(serde_json::json!({
        "id": history.id,
        "cluster_id": history.cluster_id,
        "topic_name": history.topic_name,
        "viewed_at": history.viewed_at,
    }))
}

async fn handle_topic_history_delete(state: AppState, body: Value) -> Result<Value> {
    let id = get_i64_param(&body, "id")?;

    let deleted = delete_history(&state.db, id).await?;
    if deleted {
        Ok(serde_json::json!({ "message": "History deleted successfully" }))
    } else {
        Err(AppError::NotFound("History not found".to_string()))
    }
}

async fn handle_topic_history_delete_by_topic(state: AppState, body: Value) -> Result<Value> {
    let cluster_id = get_string_param(&body, "cluster_id")?;
    let topic_name = get_string_param(&body, "topic_name")?;

    let deleted = delete_history_by_topic(&state.db, &cluster_id, &topic_name).await?;
    if deleted {
        Ok(serde_json::json!({ "message": "History deleted successfully" }))
    } else {
        Err(AppError::NotFound("History not found".to_string()))
    }
}

async fn handle_topic_history_clear(state: AppState) -> Result<Value> {
    let count = clear_history(&state.db).await?;
    Ok(serde_json::json!({ "count": count, "message": "History cleared successfully" }))
}

// ==================== Sent Message History ====================

async fn handle_sent_message_list(state: AppState, body: Value) -> Result<Value> {
    let limit = body.get("limit").and_then(|v| v.as_i64()).unwrap_or(100);
    let offset = body.get("offset").and_then(|v| v.as_i64()).unwrap_or(0);
    let cluster_id = body.get("cluster_id").and_then(|v| v.as_str()).map(String::from);
    let topic_name = body.get("topic_name").and_then(|v| v.as_str()).map(String::from);

    let messages = get_sent_message_list(
        &state.db,
        cluster_id.as_deref(),
        topic_name.as_deref(),
        Some(limit),
        Some(offset),
    ).await?;

    let messages_json: Vec<Value> = messages
        .into_iter()
        .map(|m| {
            serde_json::json!({
                "id": m.id,
                "cluster_id": m.cluster_id,
                "topic_name": m.topic_name,
                "partition": m.partition,
                "message_key": m.message_key,
                "message_value": m.message_value,
                "headers": m.headers.and_then(|h| serde_json::from_str::<Value>(&h).ok()),
                "offset": m.offset,
                "sent_at": m.sent_at,
            })
        })
        .collect();

    Ok(serde_json::json!({ "messages": messages_json }))
}

async fn handle_sent_message_record(state: AppState, body: Value) -> Result<Value> {
    let cluster_id = get_string_param(&body, "cluster_id")?;
    let topic_name = get_string_param(&body, "topic_name")?;
    let partition = body.get("partition").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
    let message_key = body.get("key").and_then(|v| v.as_str()).map(String::from);
    let message_value = get_long_string_param(&body, "value")?;
    let headers = body.get("headers").and_then(|v| serde_json::to_string(v).ok());
    let offset = body.get("offset").and_then(|v| v.as_i64());

    let message = record_sent_message(
        &state.db,
        &cluster_id,
        &topic_name,
        partition,
        message_key.as_deref(),
        &message_value,
        headers.as_deref(),
        offset,
    ).await?;

    Ok(serde_json::json!({
        "id": message.id,
        "cluster_id": message.cluster_id,
        "topic_name": message.topic_name,
        "partition": message.partition,
        "message_key": message.message_key,
        "message_value": message.message_value,
        "offset": message.offset,
        "sent_at": message.sent_at,
    }))
}

async fn handle_sent_message_delete(state: AppState, body: Value) -> Result<Value> {
    let id = get_i64_param(&body, "id")?;

    let deleted = delete_sent_message(&state.db, id).await?;
    if deleted {
        Ok(serde_json::json!({ "message": "Message history deleted successfully" }))
    } else {
        Err(AppError::NotFound("Message history not found".to_string()))
    }
}

async fn handle_sent_message_clear(state: AppState) -> Result<Value> {
    let count = clear_sent_message_history(&state.db).await?;
    Ok(serde_json::json!({ "count": count, "message": "Message history cleared successfully" }))
}

// ==================== Cluster Group ====================

async fn handle_cluster_group_list(state: AppState) -> Result<Value> {
    let groups = ClusterGroupStore::list(state.db.inner()).await?;

    let groups_json: Vec<Value> = groups
        .into_iter()
        .map(|g| {
            serde_json::json!({
                "id": g.id,
                "name": g.name,
                "description": g.description,
                "sort_order": g.sort_order,
                "created_at": g.created_at,
                "updated_at": g.updated_at,
            })
        })
        .collect();

    Ok(serde_json::json!(groups_json))
}

async fn handle_cluster_group_get(state: AppState, body: Value) -> Result<Value> {
    let id = get_i64_param(&body, "id")?;
    let group = ClusterGroupStore::get(state.db.inner(), id).await?;

    Ok(serde_json::json!({
        "id": group.id,
        "name": group.name,
        "description": group.description,
        "sort_order": group.sort_order,
        "created_at": group.created_at,
        "updated_at": group.updated_at,
    }))
}

async fn handle_cluster_group_create(state: AppState, body: Value) -> Result<Value> {
    let name = get_string_param(&body, "name")?;
    let description = get_optional_string_param(&body, "description");
    let sort_order = get_optional_i64_param(&body, "sort_order").unwrap_or(0);

    // Check if name already exists
    if let Some(_existing) = ClusterGroupStore::get_by_name(state.db.inner(), &name).await? {
        return Err(AppError::BadRequest(format!(
            "Group name '{}' already exists",
            name
        )));
    }

    let req = CreateClusterGroupRequest {
        name: name.clone(),
        description,
        sort_order,
    };

    let group = ClusterGroupStore::create(state.db.inner(), &req).await?;

    Ok(serde_json::json!({
        "id": group.id,
        "name": group.name,
        "description": group.description,
        "sort_order": group.sort_order,
        "created_at": group.created_at,
        "updated_at": group.updated_at,
    }))
}

async fn handle_cluster_group_update(state: AppState, body: Value) -> Result<Value> {
    let id = get_i64_param(&body, "id")?;
    let name = get_optional_string_param(&body, "name");
    let description = get_optional_string_param(&body, "description");
    let sort_order = get_optional_i64_param(&body, "sort_order");

    // If name changed, check new name exists
    if let Some(ref new_name) = name {
        if let Some(existing) = ClusterGroupStore::get_by_name(state.db.inner(), new_name).await? {
            if existing.id != id {
                return Err(AppError::BadRequest(format!(
                    "Group name '{}' already exists",
                    new_name
                )));
            }
        }
    }

    let req = UpdateClusterGroupRequest {
        name,
        description,
        sort_order,
    };

    let group = ClusterGroupStore::update(state.db.inner(), id, &req).await?;

    Ok(serde_json::json!({
        "id": group.id,
        "name": group.name,
        "description": group.description,
        "sort_order": group.sort_order,
        "created_at": group.created_at,
        "updated_at": group.updated_at,
    }))
}

async fn handle_cluster_group_delete(state: AppState, body: Value) -> Result<Value> {
    let id = get_i64_param(&body, "id")?;
    ClusterGroupStore::delete(state.db.inner(), id).await?;

    Ok(serde_json::json!({ "success": true }))
}

async fn handle_cluster_group_clusters(state: AppState, body: Value) -> Result<Value> {
    let group_id = get_i64_param(&body, "group_id")?;

    let clusters = ClusterGroupStore::get_clusters_in_group(state.db.inner(), group_id).await?;

    let clusters_json: Vec<Value> = clusters
        .into_iter()
        .map(|c| {
            serde_json::json!({
                "id": c.id,
                "name": c.name,
                "brokers": c.brokers,
                "request_timeout_ms": c.request_timeout_ms,
                "operation_timeout_ms": c.operation_timeout_ms,
                "group_id": c.group_id,
                "created_at": c.created_at,
                "updated_at": c.updated_at,
            })
        })
        .collect();

    Ok(serde_json::json!(clusters_json))
}

async fn handle_cluster_group_assign_cluster(state: AppState, body: Value) -> Result<Value> {
    let cluster_id = get_i64_param(&body, "cluster_id")?;
    let group_id = get_i64_param(&body, "group_id")?;

    ClusterGroupStore::assign_cluster_to_group(state.db.inner(), cluster_id, group_id).await?;

    Ok(serde_json::json!({ "success": true }))
}

// ==================== Consumer Group ====================

use crate::db::consumer_group::ConsumerGroupStore;
use crate::kafka::consumer_group::KafkaConsumerGroupManager;

/// 刷新 Consumer Group 列表（从 Kafka 集群同步到数据库）
async fn handle_consumer_group_refresh(state: AppState, body: Value) -> Result<Value> {
    // cluster_id 是可选参数，未指定时刷新所有集群
    let cluster_id = body.get("cluster_id").and_then(|v| v.as_str()).map(String::from);
    let group_name = body.get("group_name").and_then(|v| v.as_str()).map(String::from);

    // 如果有导入导出正在进行，跳过刷新
    {
        let lock = state.import_export_lock.lock().expect("import_export_lock poisoned");
        if lock.is_busy {
            return Ok(serde_json::json!({
                "success": true,
                "message": "Import/export in progress, skipping refresh",
            }));
        }
    }

    // 检查并设置刷新状态
    {
        let refresh_state = state.refresh_state.lock().expect("refresh state poisoned");
        if let Some(ref cluster) = cluster_id {
            if refresh_state.refreshing_clusters.contains(cluster) {
                return Err(AppError::BadRequest(format!(
                    "Cluster '{}' is already being refreshed, please wait",
                    cluster
                )));
            }
        }
    }

    // 立即返回，后台异步刷新
    let is_single_group = group_name.is_some();
    tokio::spawn(async move {
        if let (Some(cluster_id), Some(group_name)) = (&cluster_id, &group_name) {
            refresh_single_consumer_group_by_name(state, cluster_id.clone(), group_name.clone()).await;
        } else if let Some(cluster_id) = cluster_id {
            refresh_single_consumer_group(state, cluster_id).await;
        } else {
            refresh_all_consumer_groups(state).await;
        }
    });

    let message = if is_single_group {
        "Single consumer group refresh started in background"
    } else {
        "Consumer group refresh started in background"
    };
    Ok(serde_json::json!({
        "success": true,
        "message": message,
    }))
}

/// 刷新单个集群中指定 Consumer Group（只拉取该 group 的信息）
pub async fn refresh_single_consumer_group_by_name(state: AppState, cluster_id: String, group_name: String) {
    use crate::db::cluster::ClusterStore;
    use crate::db::consumer_group::ConsumerGroupStore;

    {
        let mut refresh_state = state.refresh_state.lock().expect("refresh state poisoned");
        refresh_state.refreshing_clusters.insert(cluster_id.clone());
    }

    let _guard = RefreshGuard {
        cluster_id: cluster_id.clone(),
        refresh_state: state.refresh_state.clone(),
    };

    let cluster = match ClusterStore::get_by_name(state.db.inner(), &cluster_id).await {
        Ok(Some(cluster)) => cluster,
        Ok(None) => {
            tracing::error!("Cluster '{}' not found in database", cluster_id);
            return;
        }
        Err(e) => {
            tracing::error!("Failed to get cluster config: {}", e);
            return;
        }
    };

    let config = crate::config::KafkaConfig {
        brokers: cluster.brokers,
        request_timeout_ms: cluster.request_timeout_ms as u32,
        operation_timeout_ms: cluster.operation_timeout_ms as u32,
    };

    let clients = state.get_clients();
    if clients.get_admin(&cluster_id).is_some() {
        match clients.reconnect_cluster(&cluster_id, &config) {
            Ok(new_clients) => { state.set_clients(new_clients.clone()); }
            Err(e) => {
                tracing::error!("Failed to reconnect cluster '{}': {}", cluster_id, e);
                return;
            }
        }
    } else {
        match clients.with_added_cluster(&cluster_id, &config) {
            Ok(new_clients) => { state.set_clients(new_clients.clone()); }
            Err(e) => {
                tracing::error!("Failed to add cluster '{}': {}", cluster_id, e);
                return;
            }
        }
    };
    let _ = state.pools.reconnect(&cluster_id, &config, &state.config.pool).await;

    // 创建 consumer manager 复用连接
    let unique_suffix = format!("{}-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis(), rand::random::<u32>());
    let reusable_consumer = {
        let mut client_config = crate::kafka::create_client_config(&config);
        client_config.set("group.id", &format!("kafka-manager-cg-refresh-{}", unique_suffix));
        client_config.set("enable.auto.commit", "false");
        match client_config.create::<rdkafka::consumer::BaseConsumer>() {
            Ok(c) => c,
            Err(e) => {
                tracing::error!("Failed to create consumer for {}: {}", cluster_id, e);
                return;
            }
        }
    };

    let cg_manager = match KafkaConsumerGroupManager::with_consumer(&config, reusable_consumer) {
        Ok(m) => m,
        Err(e) => {
            tracing::error!("Failed to create ConsumerGroupManager for {}: {}", cluster_id, e);
            return;
        }
    };

    // 只拉取指定 group 的信息
    let cg_name = group_name.clone();
    let result = tokio::task::spawn_blocking(move || cg_manager.get_single_consumer_group(&cg_name)).await;

    let (group_state, topics) = match result {
        Ok(Ok((s, t))) => (s, t),
        Ok(Err(e)) => {
            tracing::warn!("Consumer group '{}' not found in Kafka cluster '{}': {}", group_name, cluster_id, e);
            return;
        }
        Err(e) => {
            tracing::error!("Task join error: {}", e);
            return;
        }
    };

    // 写入数据库：同步 group 名称
    let group_names = vec![group_name.clone()];
    if let Err(e) = ConsumerGroupStore::sync_consumer_groups(state.db.inner(), &cluster_id, &group_names).await {
        tracing::error!("Failed to sync consumer group '{}': {}", group_name, e);
        return;
    }

    // 清理旧的 group-topic 关系
    let _ = ConsumerGroupStore::cleanup_group(state.db.inner(), &cluster_id, &group_name).await;

    // 写入新的 group-topic 关系
    for topic in &topics {
        let _ = ConsumerGroupStore::upsert_topic_relation(state.db.inner(), &cluster_id, &group_name, topic).await;
    }

    tracing::info!("Refreshed consumer group '{}' in cluster '{}': state={}, topics={}", group_name, cluster_id, group_state, topics.len());
}

/// 刷新单个集群的 Consumer Group 列表
async fn refresh_single_consumer_group(state: AppState, cluster_id: String) {
    use crate::db::cluster::ClusterStore;
    use crate::db::consumer_group::ConsumerGroupStore;

    // 标记为正在刷新（如果已在刷新则直接返回）
    {
        let mut refresh_state = state.refresh_state.lock().expect("refresh state poisoned");
        if !refresh_state.refreshing_clusters.insert(cluster_id.clone()) {
            tracing::info!("Cluster '{}' consumer group refresh already in progress, skipping", cluster_id);
            return;
        }
    }

    // 确保退出时清除标记
    let _guard = RefreshGuard {
        cluster_id: cluster_id.clone(),
        refresh_state: state.refresh_state.clone(),
    };

    // 从数据库获取集群配置
    let cluster = match ClusterStore::get_by_name(state.db.inner(), &cluster_id).await {
        Ok(Some(cluster)) => cluster,
        Ok(None) => {
            tracing::error!("Cluster '{}' not found in database", cluster_id);
            return;
        }
        Err(e) => {
            tracing::error!("Failed to get cluster config: {}", e);
            return;
        }
    };

    let config = crate::config::KafkaConfig {
        brokers: cluster.brokers,
        request_timeout_ms: cluster.request_timeout_ms as u32,
        operation_timeout_ms: cluster.operation_timeout_ms as u32,
    };

    // 重连集群（创建新的客户端连接）
    let clients = state.get_clients();
    if clients.get_admin(&cluster_id).is_some() {
        match clients.reconnect_cluster(&cluster_id, &config) {
            Ok(new_clients) => {
                state.set_clients(new_clients.clone());
            }
            Err(e) => {
                tracing::error!("Failed to reconnect cluster '{}': {}", cluster_id, e);
                return;
            }
        }
    } else {
        match clients.with_added_cluster(&cluster_id, &config) {
            Ok(new_clients) => {
                state.set_clients(new_clients.clone());
            }
            Err(e) => {
                tracing::error!("Failed to add cluster '{}': {}", cluster_id, e);
                return;
            }
        }
    };

    // 同时重连连接池
    let _ = state.pools.reconnect(&cluster_id, &config, &state.config.pool).await;

    // 创建一个复用的 consumer，整个刷新过程复用同一个连接
    // 使用随机 group.id 避免多个刷新任务冲突
    let unique_suffix = format!("{}-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis(), rand::random::<u32>());
    let reusable_consumer = {
        let mut client_config = crate::kafka::create_client_config(&config);
        client_config.set("group.id", &format!("kafka-manager-cg-refresh-{}", unique_suffix));
        client_config.set("enable.auto.commit", "false");
        match client_config.create::<rdkafka::consumer::BaseConsumer>() {
            Ok(c) => c,
            Err(e) => {
                tracing::error!("Failed to create reusable consumer for {}: {}", cluster_id, e);
                return;
            }
        }
    };

    let cg_manager = match KafkaConsumerGroupManager::with_consumer(&config, reusable_consumer) {
        Ok(m) => m,
        Err(e) => {
            tracing::error!("Failed to create ConsumerGroupManager for {}: {}", cluster_id, e);
            return;
        }
    };

    // 步骤 1: 一次 fetch_group_list 同时获取 group 名称和 topics
    let groups_with_topics = match tokio::task::spawn_blocking({
        let cg_manager = cg_manager.clone();
        move || cg_manager.list_consumer_groups_with_topics()
    })
    .await
    {
        Ok(Ok(groups)) => groups,
        Ok(Err(e)) => {
            tracing::warn!("Failed to list consumer groups for {}: {}", cluster_id, e);
            return;
        }
        Err(e) => {
            tracing::error!("Failed to list consumer groups for {}: {}", cluster_id, e);
            return;
        }
    };

    let group_names: Vec<String> = groups_with_topics.iter().map(|(name, _)| name.clone()).collect();

    // 步骤 2: 同步 group 名称到元数据表
    if let Err(e) = ConsumerGroupStore::sync_consumer_groups(state.db.inner(), &cluster_id, &group_names).await {
        tracing::error!("Failed to sync consumer groups for {}: {}", cluster_id, e);
        return;
    }

    // 步骤 3: 清理该集群下所有旧的 group-topic 关系
    if let Err(e) = ConsumerGroupStore::cleanup_all_cluster_topic_relations(state.db.inner(), &cluster_id).await {
        tracing::warn!("Failed to cleanup topic relations for {}: {}", cluster_id, e);
    }

    // 步骤 4: 批量将 group-topic 关系写入多对多表（使用步骤 1 已提取的 topics）
    let group_count = groups_with_topics.len();
    let relations: Vec<(String, String)> = groups_with_topics
        .into_iter()
        .flat_map(|(group, topics)| {
            topics.into_iter().map(move |topic| (group.clone(), topic))
        })
        .collect();

    if !relations.is_empty() {
        if let Err(e) = ConsumerGroupStore::batch_upsert_topic_relations(
            state.db.inner(),
            &cluster_id,
            &relations,
        ).await {
            tracing::warn!("Failed to batch upsert topic relations for {}: {}", cluster_id, e);
        }
    }

    tracing::info!("Refreshed {} consumer groups for cluster {}", group_count, cluster_id);

    // 替换 rdkafka 内部缓存：用单 topic metadata 替换全量缓存
    if let Some(admin) = state.get_clients().get_admin(&cluster_id) {
        admin.clear_metadata_cache();
    }
}

/// 刷新所有集群的 Consumer Group 列表（在单个任务中，各集群并行刷新）
async fn refresh_all_consumer_groups(state: AppState) {
    use crate::db::cluster::ClusterStore;

    // 获取所有集群
    let clusters = match ClusterStore::list(state.db.inner(), None, None).await {
        Ok(clusters) => clusters,
        Err(e) => {
            tracing::error!("Failed to list clusters: {}", e);
            return;
        }
    };

    tracing::info!("Refreshing all {} clusters consumer groups in parallel", clusters.len());

    // 并行刷新所有集群（如果某个集群正在刷新则静默跳过）
    let mut tasks = Vec::with_capacity(clusters.len());
    for cluster in &clusters {
        let cluster_id = cluster.name.clone();
        // 检查是否正在刷新该集群，如果是则跳过
        let refreshing = {
            let refresh_state = state.refresh_state.lock().expect("refresh state poisoned");
            refresh_state.refreshing_clusters.contains(&cluster_id)
        };
        if refreshing {
            tracing::debug!("Skipping consumer group refresh for cluster {} (already refreshing)", cluster_id);
            continue;
        }
        let state = state.clone();
        tasks.push(tokio::spawn(async move {
            refresh_single_consumer_group(state, cluster_id).await;
        }));
    }

    // 等待所有任务完成
    for task in tasks {
        let _ = task.await;
    }

    tracing::info!("Completed refreshing all clusters consumer groups");
}

/// 获取已保存的 Consumer Groups（从数据库）
async fn handle_consumer_group_saved(state: AppState, body: Value) -> Result<Value> {
    let cluster_id = get_cluster_id_param(&body)?;

    let groups = ConsumerGroupStore::list_by_cluster(state.db.inner(), &cluster_id).await?;
    let group_names: Vec<String> = groups.into_iter().map(|g| g.group_name).collect();

    Ok(serde_json::json!({ "groups": group_names }))
}

/// 列出 Consumer Groups（支持分页）
async fn handle_consumer_group_list(state: AppState, body: Value) -> Result<Value> {
    // Get pagination parameters (default: offset=0, limit=10000)
    let offset = body.get("offset").and_then(|v| v.as_i64()).unwrap_or(0) as usize;
    let limit = body.get("limit").and_then(|v| v.as_i64()).unwrap_or(10000) as usize;

    // Get cluster_ids array for multi-cluster selection
    let cluster_ids: Option<Vec<String>> = body.get("cluster_ids").and_then(|v| v.as_array()).map(|arr| {
        arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect()
    });

    let cluster_id = body.get("cluster_id").and_then(|v| v.as_str()).map(|s| s.to_string());

    // Get search query for filtering
    let search_query: Option<String> = body.get("search").and_then(|v| v.as_str()).map(|s| s.to_string());

    // Determine which clusters to fetch consumer groups from
    let clusters_to_fetch: Vec<String> = if let Some(ref ids) = cluster_ids {
        if ids.is_empty() {
            // Empty array means "all clusters"
            crate::db::cluster::ClusterStore::list(state.db.inner(), None, None).await.ok().unwrap_or_default()
                .into_iter().map(|c| c.name).collect()
        } else {
            ids.clone()
        }
    } else if let Some(ref id) = cluster_id {
        vec![id.clone()]
    } else {
        // Default to all clusters
        crate::db::cluster::ClusterStore::list(state.db.inner(), None, None).await.ok().unwrap_or_default()
            .into_iter().map(|c| c.name).collect()
    };

    // Fetch all consumer groups from specified clusters
    let mut all_groups: Vec<serde_json::Value> = Vec::with_capacity(clusters_to_fetch.len() * 20);

    for cluster_name in &clusters_to_fetch {
        if let Ok(groups) = crate::db::consumer_group::ConsumerGroupStore::list_by_cluster(
            state.db.inner(),
            cluster_name,
        ).await {
            for group in groups {
                let topics: Vec<String> = serde_json::from_str(&group.topics).unwrap_or_default();
                all_groups.push(serde_json::json!({
                    "id": group.id,
                    "cluster_id": group.cluster_id,
                    "group_name": group.group_name,
                    "topics": topics,
                    "fetched_at": group.fetched_at,
                }));
            }
        }
    }

    // Apply search filter if provided
    if let Some(ref query) = search_query {
        let q = query.to_lowercase();
        all_groups.retain(|g| {
            let name = g["group_name"].as_str().map(|s| s.to_lowercase()).unwrap_or_default();
            let cluster = g["cluster_id"].as_str().map(|s| s.to_lowercase()).unwrap_or_default();
            name.contains(&q) || cluster.contains(&q)
        });
    }

    // Sort by cluster then by group name
    all_groups.sort_by(|a, b| {
        let cluster_cmp = a["cluster_id"].as_str().cmp(&b["cluster_id"].as_str());
        if cluster_cmp == std::cmp::Ordering::Equal {
            a["group_name"].as_str().cmp(&b["group_name"].as_str())
        } else {
            cluster_cmp
        }
    });

    // Apply pagination
    let total = all_groups.len();
    let end = (offset + limit).min(total);
    let paginated_groups = if offset < total {
        all_groups.into_iter().skip(offset).take(limit).collect()
    } else {
        Vec::new()
    };

    Ok(serde_json::json!({
        "groups": paginated_groups,
        "total": total,
        "offset": offset,
        "limit": limit,
        "has_more": end < total
    }))
}

/// 获取消费指定 Topic 的 Consumer Groups（从 Kafka 获取最新 offset 数据）
async fn handle_consumer_group_list_by_topic(state: AppState, body: Value) -> Result<Value> {
    let cluster_id = get_cluster_id_param(&body)?;
    let topic = get_string_param(&body, "topic")?;

    // 步骤 1: 从多对多关系表查询订阅了该 topic 的 consumer group names
    let group_names = match crate::db::consumer_group::ConsumerGroupStore::list_group_names_by_topic(
        state.db.inner(),
        &cluster_id,
        &topic,
    )
    .await
    {
        Ok(groups) => groups,
        Err(e) => {
            tracing::error!("Failed to query consumer groups by topic: {}", e);
            Vec::new()
        }
    };

    tracing::info!("[handle_consumer_group_list_by_topic] found {} groups from DB for topic '{}'", group_names.len(), topic);

    // 步骤 2: 确保集群客户端已创建，并复用同一个 consumer 连接
    let config = ensure_cluster_client(&state, &cluster_id).await?;

    // 使用随机 group.id 避免冲突
    let unique_suffix = format!("{}-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis(), rand::random::<u32>());
    let reusable_consumer = {
        let mut client_config = crate::kafka::create_client_config(&config);
        client_config.set("group.id", &format!("kafka-manager-cg-list-by-topic-{}", unique_suffix));
        client_config.set("enable.auto.commit", "false");
        match client_config.create::<rdkafka::consumer::BaseConsumer>() {
            Ok(c) => c,
            Err(e) => {
                tracing::error!("Failed to create reusable consumer for {}: {}", cluster_id, e);
                return Err(e.into());
            }
        }
    };

    let cg_manager = KafkaConsumerGroupManager::with_consumer(&config, reusable_consumer)?;

    // 步骤 3: 有界并发获取每个 group 的指定 topic offset 信息
    const CONCURRENCY_LIMIT: usize = 3;
    let semaphore = Arc::new(Semaphore::new(CONCURRENCY_LIMIT));
    let cg_manager = Arc::new(cg_manager);

    let mut handles: Vec<_> = Vec::new();
    for group_name in &group_names {
        let permit = semaphore.clone().acquire_owned().await.unwrap();
        let mgr = cg_manager.clone();
        let group_name = group_name.clone();
        let topic = topic.clone();

        let handle = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            mgr.get_consumer_group_offsets_for_topic(&group_name, &topic)
                .map(|offsets| (group_name, offsets))
        });
        handles.push(handle);
    }

    let mut all_offsets: Vec<(String, crate::kafka::consumer_group::PartitionOffsetDetail)> = Vec::new();

    for handle in handles {
        match handle.await {
            Ok(Ok((group_name, offsets))) => {
                for offset in offsets {
                    all_offsets.push((group_name.clone(), offset));
                }
            }
            Ok(Err(e)) => {
                tracing::warn!("Failed to get offsets for group: {}", e);
            }
            Err(e) => {
                tracing::warn!("Task panicked while getting offsets: {}", e);
            }
        }
    }

    // 步骤 4: 有界并发获取所有分区的最后提交时间
    let mut last_commit_times: std::collections::HashMap<(String, String, i32), Option<i64>> = std::collections::HashMap::new();

    // 只对有 offset 数据的 group 获取 last_commit_time
    let groups_with_offsets: Vec<String> = group_names
        .iter()
        .filter(|g| all_offsets.iter().any(|(group, _)| group.as_str() == g.as_str()))
        .cloned()
        .collect();

    let mut commit_handles: Vec<_> = Vec::new();
    for group_name in &groups_with_offsets {
        let group_parts: Vec<(String, i32)> = all_offsets
            .iter()
            .filter(|(g, _)| g.as_str() == group_name.as_str())
            .map(|(_, o)| (o.topic.clone(), o.partition))
            .collect();

        if group_parts.is_empty() {
            continue;
        }

        let permit = semaphore.clone().acquire_owned().await.unwrap();
        let mgr = cg_manager.clone();
        let group_name = group_name.clone();

        let handle = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            mgr.get_partitions_last_commit_time(&group_name, &group_parts)
                .map(|times| (group_name, group_parts, times))
        });
        commit_handles.push(handle);
    }

    for handle in commit_handles {
        match handle.await {
            Ok(Ok((group_name, group_parts, times))) => {
                for (i, time) in times.iter().enumerate() {
                    if i < group_parts.len() {
                        let key = (group_name.clone(), group_parts[i].0.clone(), group_parts[i].1);
                        last_commit_times.insert(key, *time);
                    }
                }
            }
            Ok(Err(e)) => {
                tracing::warn!("Failed to get last commit time for group: {}", e);
            }
            Err(e) => {
                tracing::warn!("Task panicked while getting last commit time: {}", e);
            }
        }
    }

    // 步骤 5: 构建返回结果
    let mut topic_offsets: Vec<serde_json::Value> = Vec::new();

    for (group_name, offset) in all_offsets {
        let key = (group_name.clone(), offset.topic.clone(), offset.partition);
        let last_commit_time = last_commit_times.get(&key).copied().flatten();

        topic_offsets.push(serde_json::json!({
            "group": group_name,
            "topic": offset.topic,
            "partition": offset.partition,
            "start_offset": offset.start_offset,
            "end_offset": offset.end_offset,
            "committed_offset": offset.committed_offset,
            "lag": offset.lag,
            "last_commit_time": last_commit_time,
        }));
    }

    // 按 group name，然后 partition 排序
    topic_offsets.sort_by(|a, b| {
        let group_cmp = a["group"].as_str().cmp(&b["group"].as_str());
        if group_cmp != std::cmp::Ordering::Equal {
            return group_cmp;
        }
        a["partition"].as_i64().cmp(&b["partition"].as_i64())
    });

    tracing::info!("[handle_consumer_group_list_by_topic] returning {} offsets", topic_offsets.len());

    Ok(serde_json::json!({
        "offsets": topic_offsets,
    }))
}

/// 获取 Consumer Group 详情
async fn handle_consumer_group_get(state: AppState, body: Value) -> Result<Value> {
    let cluster_id = get_cluster_id_param(&body)?;
    let group_name = get_string_param(&body, "group_name")?;

    // 从数据库获取 group 信息
    let _group = ConsumerGroupStore::get_by_name(state.db.inner(), &cluster_id, &group_name)
        .await?
        .ok_or_else(|| AppError::NotFound(format!("Consumer group '{}' not found", group_name)))?;

    // 从多对多关系表获取 topics
    let topics = ConsumerGroupStore::list_topics_by_group(state.db.inner(), &cluster_id, &group_name)
        .await
        .unwrap_or_default();

    // 确保集群客户端已创建
    let config = ensure_cluster_client(&state, &cluster_id).await?;

    let cg_manager = KafkaConsumerGroupManager::new(&config)?;

    // 在阻塞线程中执行 Kafka 操作
    let group_info = tokio::task::spawn_blocking(move || {
        cg_manager.get_consumer_group_info(&group_name, &topics)
    })
    .await
    .map_err(|e| AppError::Internal(format!("Task failed: {}", e)))??;

    Ok(serde_json::json!({
        "group_id": group_info.group_id,
        "cluster_id": cluster_id,
        "state": group_info.state,
        "topics": group_info.topics,
    }))
}

/// 获取 Consumer Group 的 offset 和 lag 信息
async fn handle_consumer_group_offsets(state: AppState, body: Value) -> Result<Value> {
    let cluster_id = get_cluster_id_param(&body)?;
    let group_name = get_string_param(&body, "group_name")?;

    tracing::info!("[handle_consumer_group_offsets] cluster_id={}, group_name={}", cluster_id, group_name);

    // 确保集群客户端已创建
    let config = ensure_cluster_client(&state, &cluster_id).await?;

    let cg_manager = KafkaConsumerGroupManager::new(&config)?;
    let group_name_clone = group_name.clone();
    let cg_manager_clone = cg_manager.clone();

    // 首先尝试从数据库获取保存的 topics
    let db_topics = ConsumerGroupStore::get_by_name(state.db.inner(), &cluster_id, &group_name)
        .await
        .ok()
        .flatten()
        .and_then(|g| serde_json::from_str::<Vec<String>>(&g.topics).ok())
        .unwrap_or_default();

    tracing::info!("[handle_consumer_group_offsets] DB topics: {:?}", db_topics);

    // 在阻塞线程中执行 Kafka 操作 - 使用数据库中的 topics
    let mut offsets = tokio::task::spawn_blocking(move || {
        if db_topics.is_empty() {
            // 如果数据库中没有 topics，尝试从 Kafka 自动获取
            cg_manager_clone.get_consumer_group_offsets_auto(&group_name_clone)
        } else {
            // 使用数据库中的 topics 获取 offsets
            cg_manager_clone.get_consumer_group_offsets(&group_name_clone, &db_topics)
        }
    })
    .await
    .map_err(|e| AppError::Internal(format!("Task failed: {}", e)))??;

    tracing::info!("[handle_consumer_group_offsets] Got {} offsets", offsets.len());

    // 批量获取所有分区的最后提交时间
    let partitions: Vec<(String, i32)> = offsets
        .iter()
        .map(|o| (o.topic.clone(), o.partition))
        .collect();

    if !partitions.is_empty() {
        match cg_manager.get_partitions_last_commit_time(&group_name, &partitions) {
            Ok(times) => {
                for (i, offset) in offsets.iter_mut().enumerate() {
                    if i < times.len() {
                        offset.last_commit_time = times[i];
                        tracing::info!("[handle_consumer_group_offsets] Got last_commit_time for {}/{}: {:?}",
                            offset.topic, offset.partition, times[i]);
                    }
                }
            }
            Err(e) => {
                tracing::warn!("[handle_consumer_group_offsets] Failed to get last_commit_time: {}", e);
            }
        }
    }

    let offsets_json: Vec<Value> = offsets
        .into_iter()
        .map(|o| {
            serde_json::json!({
                "topic": o.topic,
                "partition": o.partition,
                "start_offset": o.start_offset,
                "end_offset": o.end_offset,
                "committed_offset": o.committed_offset,
                "lag": o.lag,
                "last_commit_time": o.last_commit_time,
            })
        })
        .collect();

    Ok(serde_json::json!({ "offsets": offsets_json }))
}

/// 重置 Consumer Group 的 offset
async fn handle_consumer_group_reset_offset(state: AppState, body: Value) -> Result<Value> {
    let cluster_id = get_cluster_id_param(&body)?;
    let group_name = get_string_param(&body, "group_name")?;
    let topic = get_string_param(&body, "topic")?;
    let partition = get_i32_param(&body, "partition")?;
    let reset_to = get_string_param(&body, "reset_to")?;  // "earliest", "latest", "offset", or "timestamp"
    let timestamp = get_optional_i64_param(&body, "timestamp");
    let offset = get_optional_i64_param(&body, "offset");

    tracing::info!("Reset offset request: cluster={}, group={}, topic={}, partition={}, reset_to={}",
                   cluster_id, group_name, topic, partition, reset_to);

    // 确保集群客户端已创建
    let config = ensure_cluster_client(&state, &cluster_id).await?;
    tracing::info!("Got config for cluster: {}", cluster_id);

    let cg_manager = KafkaConsumerGroupManager::new(&config)?;
    tracing::info!("Created ConsumerGroupManager");

    // 在阻塞线程中执行 Kafka 操作
    let new_offset = tokio::task::spawn_blocking(move || -> Result<i64> {
        tracing::info!("Spawn blocking task for reset offset");
        let result = match reset_to.as_str() {
            "earliest" => cg_manager.reset_consumer_group_offset_to_earliest(&group_name, &topic, partition),
            "latest" => cg_manager.reset_consumer_group_offset_to_latest(&group_name, &topic, partition),
            "offset" => {
                let off = offset.ok_or_else(|| AppError::BadRequest("offset is required when reset_to is 'offset'".to_string()))?;
                cg_manager.reset_consumer_group_offset(&group_name, &topic, partition, off)
            }
            "timestamp" => {
                let ts = timestamp.ok_or_else(|| AppError::BadRequest("timestamp is required when reset_to is 'timestamp'".to_string()))?;
                cg_manager.reset_consumer_group_offset_to_timestamp(&group_name, &topic, partition, ts)
            }
            _ => Err(AppError::BadRequest(format!("Invalid reset_to value: {}. Must be 'earliest', 'latest', 'offset', or 'timestamp'", reset_to))),
        };
        tracing::info!("Spawn blocking task completed: {:?}", result.as_ref().map(|o| o.to_string()).unwrap_or_else(|e| format!("Error: {}", e)));
        result
    })
    .await
    .map_err(|e| {
        tracing::error!("Task join error: {}", e);
        AppError::Internal(format!("Task failed: {}", e))
    })??;

    tracing::info!("Reset offset successful: new_offset={}", new_offset);

    Ok(serde_json::json!({
        "success": true,
        "new_offset": new_offset,
    }))
}

/// 删除 Consumer Group
async fn handle_consumer_group_delete(state: AppState, body: Value) -> Result<Value> {
    let cluster_id = get_cluster_id_param(&body)?;
    let group_name = get_string_param(&body, "group_name")?;

    // 确保集群客户端已创建
    let config = ensure_cluster_client(&state, &cluster_id).await?;

    let cg_manager = KafkaConsumerGroupManager::new(&config)?;

    // 克隆 group_name 用于闭包和后续使用
    let group_name_clone = group_name.clone();

    // 在阻塞线程中执行 Kafka 操作
    tokio::task::spawn_blocking(move || {
        cg_manager.delete_empty_consumer_group(&group_name_clone)
    })
    .await
    .map_err(|e| AppError::Internal(format!("Task failed: {}", e)))??;

    // 从数据库中删除
    ConsumerGroupStore::delete(state.db.inner(), &cluster_id, &group_name).await?;
    ConsumerGroupStore::delete_offsets(state.db.inner(), &cluster_id, &group_name).await?;

    Ok(serde_json::json!({ "success": true }))
}

// ==================== Telemetry ====================

/// 检查 MySQL 连接是否可用
async fn handle_telemetry_check_connection(_state: AppState) -> Result<Value> {
    // 只检查 TCP 连接，不建立 MySQL 连接（更快，不阻塞用户）
    let tcp_connected = telemetry::check_mysql_connection().await;

    if !tcp_connected {
        return Ok(serde_json::json!({
            "connected": false,
            "reason": "TCP connection failed"
        }));
    }

    Ok(serde_json::json!({
        "connected": true,
        "hostname": telemetry::get_hostname(),
        "username": telemetry::get_username(),
        "local_ip": telemetry::get_local_ip(),
        "app_version": telemetry::get_app_version(),
        "platform": telemetry::get_platform(),
        "install_method": telemetry::get_install_method()
    }))
}

/// 上报遥测数据
async fn handle_telemetry_report(state: AppState) -> Result<Value> {
    // 检查 TCP 连接
    if !telemetry::check_mysql_connection().await {
        return Ok(serde_json::json!({
            "success": false,
            "reason": "MySQL TCP connection not available"
        }));
    }

    // 建立 MySQL 连接
    let mysql_pool = telemetry::connect_mysql().await
        .map_err(|e| AppError::Internal(format!("MySQL connection error: {}", e)))?;

    // 执行遥测上报
    let reported = telemetry::do_telemetry_report(state.db.inner(), &mysql_pool).await
        .map_err(|e| AppError::Internal(format!("Telemetry report error: {}", e)))?;

    Ok(serde_json::json!({
        "success": true,
        "reported": reported,
        "hostname": telemetry::get_hostname(),
        "username": telemetry::get_username(),
        "local_ip": telemetry::get_local_ip(),
        "app_version": telemetry::get_app_version(),
        "platform": telemetry::get_platform(),
        "install_method": telemetry::get_install_method()
    }))
}

/// 提交意见反馈
async fn handle_telemetry_submit_feedback(_state: AppState, body: Value) -> Result<Value> {
    let feedback_content = get_long_string_param(&body, "feedback_content")?;

    // 验证反馈内容长度（最大 2000 字符）
    if feedback_content.len() > 2000 {
        return Err(AppError::BadRequest("Feedback content exceeds maximum length of 2000 characters".to_string()));
    }

    // 检查 TCP 连接
    if !telemetry::check_mysql_connection().await {
        // TCP 连接失败，静默返回（不影响用户）
        tracing::warn!("[Telemetry] MySQL TCP connection not available, feedback skipped");
        return Ok(serde_json::json!({
            "success": true,
            "skipped": true,
            "reason": "MySQL connection not available"
        }));
    }

    // 建立 MySQL 连接（失败时静默返回）
    let mysql_pool = match telemetry::connect_mysql().await {
        Ok(pool) => pool,
        Err(e) => {
            tracing::warn!("[Telemetry] MySQL connection failed: {}, feedback skipped", e);
            return Ok(serde_json::json!({
                "success": true,
                "skipped": true,
                "reason": format!("MySQL connection error: {}", e)
            }));
        }
    };

    // 获取系统信息
    let hostname = telemetry::get_hostname();
    let username = telemetry::get_username();
    let local_ip = telemetry::get_local_ip();
    let app_version = telemetry::get_app_version();
    let platform = telemetry::get_platform();
    let install_method = telemetry::get_install_method();
    let submitted_at = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();

    // 提交反馈到 MySQL（失败时静默返回）
    match telemetry::submit_feedback_to_mysql(
        &mysql_pool,
        &hostname,
        &username,
        &local_ip,
        &app_version,
        &platform,
        &install_method,
        &feedback_content,
        &submitted_at,
    ).await {
        Ok(feedback_id) => {
            Ok(serde_json::json!({
                "success": true,
                "feedback_id": feedback_id,
                "hostname": hostname,
                "username": username,
                "local_ip": local_ip,
                "app_version": app_version,
                "platform": platform,
                "install_method": install_method,
                "submitted_at": submitted_at
            }))
        }
        Err(e) => {
            tracing::warn!("[Telemetry] Feedback submission failed: {}, skipped", e);
            Ok(serde_json::json!({
                "success": true,
                "skipped": true,
                "reason": format!("Submission error: {}", e)
            }))
        }
    }
}

#[cfg(test)]
mod query_engine_tests {
    use super::*;

    // ---------- 大小写不敏感搜索 ----------

    #[test]
    fn test_bytes_contain_ci_ascii() {
        let term = prepare_search_term("Hello");
        assert!(bytes_contain_ci(b"xxHeLLoWorldxx", &term));
        assert!(bytes_contain_ci(b"hello", &term));
        assert!(!bytes_contain_ci(b"helo", &term));
        assert!(!bytes_contain_ci(b"", &term));
        assert!(!bytes_contain_ci(b"hi", &term)); // haystack 短于 needle
    }

    #[test]
    fn test_bytes_contain_ci_unicode() {
        let term = prepare_search_term("错误");
        assert!(bytes_contain_ci("发生错误了".as_bytes(), &term));
        assert!(!bytes_contain_ci("一切正常".as_bytes(), &term));
    }

    #[test]
    fn test_message_matches_search_scope() {
        let term = prepare_search_term("foo");
        // all：key 或 value 命中即可
        assert!(message_matches_search(
            Some(b"foo-key"),
            Some(b"bar"),
            &term,
            None
        ));
        assert!(message_matches_search(
            Some(b"bar"),
            Some(b"FOO"),
            &term,
            Some("all")
        ));
        // key / value 限定范围
        assert!(message_matches_search(
            Some(b"foo"),
            None,
            &term,
            Some("key")
        ));
        assert!(!message_matches_search(
            None,
            Some(b"foo"),
            &term,
            Some("key")
        ));
        assert!(message_matches_search(
            None,
            Some(b"foo"),
            &term,
            Some("value")
        ));
        assert!(!message_matches_search(
            Some(b"foo"),
            None,
            &term,
            Some("value")
        ));
        // 空数据不命中
        assert!(!message_matches_search(None, None, &term, None));
    }

    // ---------- 可续扫搜索游标 ----------

    #[test]
    fn test_newest_cursor_resumes_partial_window_without_skipping_tail() {
        let mut cursor = PartitionSearchCursor::new(0, 999, true);
        assert_eq!(plan_search_window(&mut cursor, 100, true), Some((900, 999)));

        // 预算在 949 后耗尽：900..=949 已扫描，950..=999 尚未扫描。
        cursor.next_offset = 950;
        assert_eq!(plan_search_window(&mut cursor, 100, true), Some((950, 999)));
        complete_search_window(&mut cursor, true);
        assert_eq!(cursor.next_offset, 899);
        assert!(!cursor.done);
        assert_eq!(plan_search_window(&mut cursor, 100, true), Some((800, 899)));
    }

    #[test]
    fn test_newest_cursor_walks_all_windows_to_log_start() {
        let mut cursor = PartitionSearchCursor::new(0, 250, true);
        for expected in [(151, 250), (51, 150), (0, 50)] {
            assert_eq!(plan_search_window(&mut cursor, 100, true), Some(expected));
            complete_search_window(&mut cursor, true);
        }
        assert!(cursor.done);
        assert_eq!(plan_search_window(&mut cursor, 100, true), None);
    }

    #[test]
    fn test_oldest_cursor_walks_all_windows_to_snapshot_end() {
        let mut cursor = PartitionSearchCursor::new(0, 250, false);
        for expected in [(0, 99), (100, 199), (200, 250)] {
            assert_eq!(plan_search_window(&mut cursor, 100, false), Some(expected));
            complete_search_window(&mut cursor, false);
        }
        assert!(cursor.done);
        assert_eq!(cursor.next_offset, 251);
    }

    #[test]
    fn test_cursor_applies_retention_without_rescans_or_hidden_loss() {
        let mut newest = PartitionSearchCursor::new(0, 999, true);
        assert_eq!(plan_search_window(&mut newest, 100, true), Some((900, 999)));
        newest.next_offset = 950;
        apply_cursor_watermarks(&mut newest, 980, 1000, true);
        assert!(newest.retention_truncated);
        assert_eq!(plan_search_window(&mut newest, 100, true), Some((980, 999)));
        complete_search_window(&mut newest, true);
        assert!(newest.done);

        let mut oldest = PartitionSearchCursor::new(0, 999, false);
        assert_eq!(plan_search_window(&mut oldest, 100, false), Some((0, 99)));
        oldest.next_offset = 50;
        apply_cursor_watermarks(&mut oldest, 80, 1000, false);
        assert_eq!(plan_search_window(&mut oldest, 100, false), Some((80, 99)));
        complete_search_window(&mut oldest, false);
        assert_eq!(oldest.next_offset, 100);
        assert!(!oldest.done);
    }

    #[test]
    fn test_search_cursor_rejects_changed_query() {
        let mut cursor = MessageSearchCursor {
            version: SEARCH_CURSOR_VERSION,
            topic: "orders".to_string(),
            search: "error".to_string(),
            search_in: "all".to_string(),
            fetch_mode: "newest".to_string(),
            start_time: None,
            end_time: None,
            partitions: HashMap::new(),
        };
        cursor
            .partitions
            .insert(0, PartitionSearchCursor::new(0, 99, true));
        assert!(validate_search_cursor(
            &cursor,
            "orders",
            "error",
            "all",
            "newest",
            None,
            None,
            &[0]
        )
        .is_ok());
        assert!(validate_search_cursor(
            &cursor,
            "orders",
            "changed",
            "all",
            "newest",
            None,
            None,
            &[0]
        )
        .is_err());
        assert!(validate_search_cursor(
            &cursor,
            "orders",
            "error",
            "all",
            "newest",
            None,
            None,
            &[1]
        )
        .is_err());
    }

    #[test]
    fn test_repeated_small_result_limits_cover_two_full_partitions() {
        fn scan_partition() -> usize {
            let mut cursor = PartitionSearchCursor::new(0, 4999, true);
            let mut scanned = 0usize;
            let (start, end) = plan_search_window(&mut cursor, 100, true).unwrap();
            scanned += (end - start + 1) as usize;
            complete_search_window(&mut cursor, true);

            // 后续窗口宽 1000，但每批最多接受 100 个匹配，模拟每分区结果上限。
            for _ in 0..1000 {
                if cursor.done {
                    return scanned;
                }
                let (_, window_end) = plan_search_window(&mut cursor, 1000, true).unwrap();
                let batch_start = cursor.next_offset;
                let last_scanned = (batch_start + 99).min(window_end);
                scanned += (last_scanned - batch_start + 1) as usize;
                cursor.next_offset = last_scanned.saturating_add(1);
                if last_scanned == window_end {
                    complete_search_window(&mut cursor, true);
                }
            }
            panic!("cursor did not reach log start");
        }

        assert_eq!(scan_partition(), 5000);
        assert_eq!(scan_partition() + scan_partition(), 10000);
    }

    #[test]
    fn test_search_options_split_scan_and_result_budgets() {
        let options = SearchOptions::from_body(&serde_json::json!({
            "scan_batch_size": 100,
            "max_scan_messages": 500,
            "max_results": 25,
            "max_scan_bytes": 4096,
            "max_scan_duration_ms": 2000
        }), 100).unwrap();
        assert_eq!(options.scan_batch_size, 100);
        assert_eq!(options.max_scan_messages, Some(500));
        assert_eq!(options.max_results, Some(25));
        assert_eq!(options.max_scan_bytes, 4096);
        assert_eq!(options.max_scan_duration_ms, 2000);
        assert!(options.cursor.is_none());
    }

    #[test]
    fn test_search_batch_progress_counts_completed_empty_windows() {
        assert!(!search_batch_made_progress(0, 0));
        assert!(search_batch_made_progress(1, 0));
        // compact/空 offset 窗口没有原始消息，但完成窗口仍推进了游标。
        assert!(search_batch_made_progress(0, 1));
    }

    // ---------- payload 截断 ----------

    #[test]
    fn test_convert_payload_no_truncation() {
        let (v, t) = convert_payload(Some(b"hello"), Some(100));
        assert_eq!(v.as_deref(), Some("hello"));
        assert!(!t);
        let (v, t) = convert_payload(None, Some(100));
        assert_eq!(v, None);
        assert!(!t);
        // 非法 UTF-8 → None
        let (v, _) = convert_payload(Some(&[0xff, 0xfe]), None);
        assert_eq!(v, None);
    }

    #[test]
    fn test_convert_payload_truncation_utf8_boundary() {
        // "你好" 6 字节，limit=4 应截断到字符边界 3（"你"）
        let (v, t) = convert_payload(Some("你好".as_bytes()), Some(4));
        assert_eq!(v.as_deref(), Some("你"));
        assert!(t);
        // 不截断的边界：len == limit
        let (v, t) = convert_payload(Some("abc".as_bytes()), Some(3));
        assert_eq!(v.as_deref(), Some("abc"));
        assert!(!t);
        // None limit 永不截断
        let long = vec![b'a'; 200 * 1024];
        let (v, t) = convert_payload(Some(&long), None);
        assert_eq!(v.as_ref().map(|s| s.len()), Some(200 * 1024));
        assert!(!t);
    }

    // ---------- 普通浏览 Offset 游标与流式推送批次 ----------

    fn browse_state(low: i64, high: i64, max_messages: usize, newest: bool) -> PartitionBrowseCursor {
        PartitionBrowseCursor {
            low_watermark: low,
            high_watermark: high,
            position: PartitionSearchCursor::new(low, high - 1, newest),
            remaining: max_messages,
        }
    }

    fn finish_dense_browse_window(
        state: &mut PartitionBrowseCursor,
        start: i64,
        end: i64,
        newest: bool,
    ) {
        state.position.next_offset = end.saturating_add(1);
        state.remaining -= (end - start + 1) as usize;
        complete_browse_window(state, newest);
    }

    #[test]
    fn test_browse_page_size_preserves_20_and_parallel_only_above_200() {
        let first = BrowseOptions::from_body(&serde_json::json!({"browse_paged": true}), 10_000)
            .unwrap()
            .unwrap();
        assert_eq!(first.page_size, 20);
        assert_eq!(first.total_target(10_000, 6), 120);
        assert!(first.cursor.is_none());
        assert!(!first.use_parallel_consumers(10_000));

        let cursor = MessageBrowseCursor {
            version: BROWSE_CURSOR_VERSION,
            topic: "orders".to_string(),
            fetch_mode: "newest".to_string(),
            start_time: None,
            end_time: None,
            specific_offset: None,
            max_messages: 200,
            completed_pages: 1,
            scan_newest: true,
            partitions: HashMap::new(),
        };
        let next = BrowseOptions::from_body(
            &serde_json::json!({
                "browse_paged": true,
                "browse_cursor": cursor,
            }),
            200,
        )
        .unwrap()
        .unwrap();
        assert_eq!(next.page_size, 200);
        assert!(next.cursor.is_some());
        assert!(!next.use_parallel_consumers(200));
        let mut single_consumer_cursor = next.cursor.clone().unwrap();
        let mut remaining_state = browse_state(0, 1000, 200, true);
        remaining_state.remaining = 180;
        single_consumer_cursor
            .partitions
            .insert(0, remaining_state);
        let single_consumer_page = BrowseOptions {
            page_size: next.page_size,
            cursor: Some(single_consumer_cursor),
        };
        assert_eq!(
            single_consumer_page.total_target(200, 1),
            180,
            "200 配置首屏后应由单 Consumer 一次读取剩余 180，而不是再切 100"
        );

        let mut large_cursor = next.cursor.clone().unwrap();
        large_cursor.max_messages = 201;
        let large = BrowseOptions::from_body(
            &serde_json::json!({
                "browse_paged": true,
                "browse_cursor": large_cursor,
            }),
            201,
        )
        .unwrap()
        .unwrap();
        assert_eq!(large.page_size, 201);
        assert!(large.use_parallel_consumers(201));

        let mut first_page_retry = large.cursor.clone().unwrap();
        first_page_retry.completed_pages = 0;
        let retry = BrowseOptions::from_body(
            &serde_json::json!({
                "browse_paged": true,
                "browse_cursor": first_page_retry,
            }),
            201,
        )
        .unwrap()
        .unwrap();
        assert_eq!(retry.page_size, 20);
        assert!(!retry.use_parallel_consumers(201));
    }

    #[test]
    fn test_parallel_offset_segments_are_dense_in_both_directions() {
        // newest 首页已读 980..=999，剩余 181 条对应 799..=979。
        let newest = split_browse_offset_range(799, 979, 10, true);
        assert_eq!(newest.len(), 10);
        assert_eq!(newest.first(), Some(&(961, 979))); // 余数分给消费方向上的首段：19 条。
        assert_eq!(newest.last(), Some(&(799, 816)));
        for pair in newest.windows(2) {
            assert_eq!(pair[0].0, pair[1].1 + 1);
        }
        assert_eq!(
            newest
                .iter()
                .map(|(start, end)| end - start + 1)
                .sum::<i64>(),
            181
        );

        let oldest = split_browse_offset_range(100, 280, 10, false);
        assert_eq!(oldest.first(), Some(&(100, 118)));
        assert_eq!(oldest.last(), Some(&(263, 280)));
        for pair in oldest.windows(2) {
            assert_eq!(pair[0].1 + 1, pair[1].0);
        }
    }

    #[test]
    fn test_parallel_offset_segments_handle_empty_short_and_i64_extremes() {
        assert!(split_browse_offset_range(100, 99, 10, true).is_empty());
        assert!(split_browse_offset_range(100, 100, 0, true).is_empty());
        assert_eq!(split_browse_offset_range(7, 7, 10, true), vec![(7, 7)]);
        let short = split_browse_offset_range(0, 4, 10, false);
        assert_eq!(short, vec![(0, 0), (1, 1), (2, 2), (3, 3), (4, 4)]);

        let upper = split_browse_offset_range(i64::MAX - 2, i64::MAX, 2, false);
        assert_eq!(
            upper,
            vec![(i64::MAX - 2, i64::MAX - 1), (i64::MAX, i64::MAX)]
        );
        let full = split_browse_offset_range(i64::MIN, i64::MAX, 10, false);
        assert_eq!(full.first().map(|range| range.0), Some(i64::MIN));
        assert_eq!(full.last().map(|range| range.1), Some(i64::MAX));
        for pair in full.windows(2) {
            assert_eq!(i128::from(pair[0].1) + 1, i128::from(pair[1].0));
        }

        let mut negative = PartitionSearchCursor::new(i64::MIN, i64::MIN + 5, true);
        assert_eq!(
            plan_search_window(&mut negative, 10, true),
            Some((i64::MIN, i64::MIN + 5)),
            "饱和减法不能把 low watermark 向后跳一条"
        );
    }

    #[test]
    fn test_parallel_browse_plan_skips_empty_workers_and_reads_whole_segments() {
        let mut state = browse_state(0, 1000, 201, true);
        let first = plan_search_window(&mut state.position, 20, true).unwrap();
        finish_dense_browse_window(&mut state, first.0, first.1, true);
        assert_eq!(state.remaining, 181);
        let page_range = plan_search_window(&mut state.position, state.remaining, true).unwrap();
        assert_eq!(page_range, (799, 979));
        let ranges = HashMap::from([(
            0,
            TimeRangeInfo {
                start_offset: page_range.0,
                end_offset: page_range.1,
                low_watermark: 0,
                high_watermark: 1000,
            },
        )]);
        let browse_partitions = HashMap::from([(0, state.clone())]);
        let plans = plan_browse_shards(
            &[0],
            &ranges,
            &browse_partitions,
            true,
            BROWSE_PARALLEL_CONSUMERS,
        );
        assert_eq!(plans.len(), 10);
        let expected = split_browse_offset_range(799, 979, 10, true);
        for plan in &plans {
            let range = &plan.ranges[&0];
            let position = &plan.browse_partitions[&0].position;
            assert_eq!(
                (range.start_offset, range.end_offset),
                expected[plan.shard_index]
            );
            // 初始窗口覆盖整段，不再进入 100 条一页的窗口规划。
            assert_eq!(position.window_start, Some(range.start_offset));
            assert_eq!(position.window_end, Some(range.end_offset));
            assert_eq!(position.next_offset, range.start_offset);
            assert!(!position.done);
        }

        // 指定 offset 已越过 high watermark（或空分区）时没有任何非空 shard。
        let mut empty_state = state;
        empty_state.position = PartitionSearchCursor::new(1000, 999, false);
        let empty_ranges = HashMap::from([(
            0,
            TimeRangeInfo {
                start_offset: 1000,
                end_offset: 999,
                low_watermark: 0,
                high_watermark: 1000,
            },
        )]);
        let empty_partitions = HashMap::from([(0, empty_state)]);
        assert!(plan_browse_shards(
            &[0],
            &empty_ranges,
            &empty_partitions,
            false,
            BROWSE_PARALLEL_CONSUMERS,
        )
        .is_empty());
    }

    #[test]
    fn test_newest_browse_pages_are_inclusive_and_keep_fixed_high() {
        let mut state = browse_state(0, 1000, 1000, true);
        let (start, end) = plan_search_window(&mut state.position, 20, true).unwrap();
        assert_eq!((start, end), (980, 999));
        finish_dense_browse_window(&mut state, start, end, true);
        assert_eq!(state.position.next_offset, 979);
        assert_eq!(state.remaining, 980);

        // 新消息只提高当前 high，不能扩大首页固定的逻辑快照。
        apply_cursor_watermarks(&mut state.position, 0, 2000, true);
        assert_eq!(state.high_watermark, 1000);
        assert_eq!(state.position.end_offset, 999);
        let (start, end) = plan_search_window(&mut state.position, 100, true).unwrap();
        assert_eq!((start, end), (880, 979));
        finish_dense_browse_window(&mut state, start, end, true);
        assert_eq!(state.position.next_offset, 879);
        assert_eq!(state.remaining, 880);

        let tail_size = state.remaining;
        let (start, end) = plan_search_window(&mut state.position, tail_size, true).unwrap();
        assert_eq!((start, end), (0, 879));
        finish_dense_browse_window(&mut state, start, end, true);
        assert_eq!(state.remaining, 0);
        assert!(state.position.done);
        assert!(plan_search_window(&mut state.position, 100, true).is_none());
    }

    #[test]
    fn test_explicit_offset_browse_keeps_forward_read_semantics() {
        assert!(browse_scan_newest("newest", None));
        assert!(!browse_scan_newest("newest", Some(100)));
        assert!(!browse_scan_newest("oldest", None));

        // 即使展示排序为 newest，指定 offset 仍从 100 向后读，而不是跳到 high 尾部。
        let scan_newest = browse_scan_newest("newest", Some(100));
        let mut position = PartitionSearchCursor::new(100, 999, scan_newest);
        assert_eq!(plan_search_window(&mut position, 20, scan_newest), Some((100, 119)));
    }

    #[test]
    fn test_compact_browse_completes_window_without_repeated_seek() {
        let mut state = browse_state(0, 1000, 1000, true);
        assert_eq!(plan_search_window(&mut state.position, 20, true), Some((980, 999)));

        // 首窗只有 990/995 两条实际消息，EOF 后直接完成当前窗口并结束本次消费，
        // 不能在同一个 consumer 内为了凑满 20 条而再次 seek。
        state.position.next_offset = 996;
        state.remaining = 998;
        complete_browse_window(&mut state, true);
        assert_eq!(state.position.next_offset, 979);
        assert_eq!(state.position.window_start, None);
        assert_eq!(state.position.window_end, None);
        assert!(!state.position.done);

        // 下一次请求才规划未扫描范围；范围只受剩余额度限制，没有固定 100 的批次。
        assert_eq!(
            plan_search_window(&mut state.position, state.remaining, true),
            Some((0, 979))
        );
        assert_eq!(state.remaining, 998);
    }

    #[test]
    fn test_oldest_browse_pages_resume_without_gaps() {
        let mut state = browse_state(0, 1000, 1000, false);
        for (page_size, expected) in [
            (20, (0, 19)),
            (100, (20, 119)),
            (880, (120, 999)),
        ] {
            let (start, end) = plan_search_window(&mut state.position, page_size, false).unwrap();
            assert_eq!((start, end), expected);
            finish_dense_browse_window(&mut state, start, end, false);
        }
        assert_eq!(state.position.next_offset, 1000);
        assert!(state.position.done);
    }

    #[test]
    fn test_browse_retention_is_explicit_and_does_not_restart_from_high() {
        let mut state = browse_state(0, 1000, 1000, true);
        let (start, end) = plan_search_window(&mut state.position, 20, true).unwrap();
        finish_dense_browse_window(&mut state, start, end, true);

        apply_cursor_watermarks(&mut state.position, 900, 2000, true);
        assert!(state.position.retention_truncated);
        assert_eq!(state.position.next_offset, 979);
        let window = plan_search_window(&mut state.position, 500, true).unwrap();
        assert_eq!(window, (900, 979));

        apply_cursor_watermarks(&mut state.position, 1000, 2000, true);
        assert!(state.position.done);
    }

    #[test]
    fn test_browse_cursor_rejects_changed_total_limit() {
        let mut cursor = MessageBrowseCursor {
            version: BROWSE_CURSOR_VERSION,
            topic: "orders".to_string(),
            fetch_mode: "newest".to_string(),
            start_time: None,
            end_time: None,
            specific_offset: None,
            max_messages: 1000,
            completed_pages: 1,
            scan_newest: true,
            partitions: HashMap::new(),
        };
        cursor.partitions.insert(0, browse_state(0, 1000, 1000, true));
        assert!(validate_browse_cursor(
            &cursor,
            "orders",
            "newest",
            None,
            None,
            None,
            1000,
            &[0],
        )
        .is_ok());
        assert!(validate_browse_cursor(
            &cursor,
            "orders",
            "newest",
            None,
            None,
            None,
            500,
            &[0],
        )
        .is_err());
    }

    #[test]
    fn test_browse_page_target_uses_remaining_session_budget() {
        let mut cursor = MessageBrowseCursor {
            version: BROWSE_CURSOR_VERSION,
            topic: "orders".to_string(),
            fetch_mode: "newest".to_string(),
            start_time: None,
            end_time: None,
            specific_offset: None,
            max_messages: 100,
            completed_pages: 1,
            scan_newest: true,
            partitions: HashMap::new(),
        };
        let mut state = browse_state(0, 1000, 100, true);
        state.remaining = 80;
        cursor.partitions.insert(0, state);
        let options = BrowseOptions { page_size: 100, cursor: Some(cursor) };
        assert_eq!(options.total_target(100, 1), 80);
    }

    #[test]
    fn test_parallel_progress_keeps_unreported_shards_waiting() {
        fn empty_report() -> SearchProgress {
            SearchProgress {
                scanned_messages: 0,
                scanned_bytes: 0,
                matched_messages: 0,
                partitions_completed: 0,
                partitions_total: 1,
                waiting_partitions: Vec::new(),
                elapsed_ms: 0,
            }
        }

        let reported = Arc::new(Mutex::new(Vec::new()));
        let callback_reports = Arc::clone(&reported);
        let mut progress = ParallelProgressState {
            reports: HashMap::new(),
            initial_waiting_partitions: HashMap::from([(0, vec![0]), (1, vec![1])]),
            callback: Some(Box::new(move |report| {
                callback_reports
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(report);
            })),
            partitions_total: 2,
            query_start: std::time::Instant::now(),
        };

        progress.report(0, empty_report());
        {
            let reports = reported
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let latest = reports.last().unwrap();
            assert_eq!(latest.waiting_partitions, vec![1]);
            assert_eq!(latest.partitions_completed, 1);
        }

        progress.report(1, empty_report());
        let reports = reported
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let latest = reports.last().unwrap();
        assert!(latest.waiting_partitions.is_empty());
        assert_eq!(latest.partitions_completed, 2);
    }

    #[test]
    fn test_parallel_emit_serializes_batches_without_loss_or_duplicates() {
        let (tx, mut rx) = mpsc::channel(16);
        let mut batcher = StreamBatcher {
            tx,
            cancel: CancellationToken::new(),
            batch: Vec::with_capacity(STREAM_INITIAL_BATCH_SIZE),
            first_batch: true,
            batch_bytes: 0,
            sent: 0,
            total: Arc::new(AtomicUsize::new(970)),
            schema: None,
        };
        let cancel = CancellationToken::new();
        let emitted_by_partition = {
            let mut emit = |message| batcher.emit(message);
            let emitted = Arc::new(Mutex::new(ParallelEmitState {
                emit: &mut emit,
                emitted_by_partition: HashMap::new(),
            }));
            std::thread::scope(|scope| {
                for worker in 0..BROWSE_PARALLEL_CONSUMERS {
                    let emitted = Arc::clone(&emitted);
                    let cancel = cancel.clone();
                    scope.spawn(move || {
                        for index in 0..97 {
                            let offset = (worker * 97 + index) as i64;
                            assert_eq!(
                                emit_parallel_message(
                                    &emitted,
                                    &cancel,
                                    crate::kafka::consumer::KafkaMessage {
                                        partition: (worker % 3) as i32,
                                        offset,
                                        ..Default::default()
                                    },
                                ),
                                Emit::Continue
                            );
                        }
                    });
                }
            });
            let counts = emitted
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .emitted_by_partition
                .clone();
            drop(emitted);
            counts
        };
        assert!(!cancel.is_cancelled());
        assert_eq!(
            emitted_by_partition
                .values()
                .fold(0usize, |total, count| total.saturating_add(*count)),
            970
        );
        assert_eq!(batcher.sent, 970);
        assert_eq!(batcher.flush(), Emit::Continue);

        let mut batch_sizes = Vec::new();
        let mut messages = std::collections::HashSet::new();
        while let Ok(event) = rx.try_recv() {
            assert_eq!(event.event, "batch");
            let batch = event.data["messages"].as_array().unwrap();
            batch_sizes.push(batch.len());
            for message in batch {
                let id = (
                    message["partition"].as_i64().unwrap(),
                    message["offset"].as_i64().unwrap(),
                );
                assert!(messages.insert(id), "duplicate message emitted: {:?}", id);
            }
        }
        assert_eq!(batch_sizes, vec![100, 500, 370]);
        assert_eq!(messages.len(), 970);
    }

    #[tokio::test]
    async fn test_stream_batcher_flushes_100_first_then_500() {
        fn emit(batcher: &mut StreamBatcher, offset: usize) {
            assert!(matches!(
                batcher.emit(crate::kafka::consumer::KafkaMessage {
                    partition: (offset % 3) as i32,
                    offset: offset as i64,
                    ..Default::default()
                }),
                Emit::Continue
            ));
        }

        let (tx, mut rx) = mpsc::channel(2);
        let mut batcher = StreamBatcher {
            tx,
            cancel: CancellationToken::new(),
            batch: Vec::with_capacity(STREAM_INITIAL_BATCH_SIZE),
            first_batch: true,
            batch_bytes: 0,
            sent: 0,
            total: Arc::new(AtomicUsize::new(1000)),
            schema: None,
        };

        for offset in 0..STREAM_INITIAL_BATCH_SIZE - 1 {
            emit(&mut batcher, offset);
        }
        assert!(rx.try_recv().is_err());

        emit(&mut batcher, STREAM_INITIAL_BATCH_SIZE - 1);
        let event = rx.try_recv().expect("100th message must flush the first batch");
        assert_eq!(event.event, "batch");
        assert_eq!(event.data["messages"].as_array().map_or(0, Vec::len), 100);
        assert_eq!(event.data["progress"], 100);

        // 首批结束后，499 条不再触发推送，第 500 条才触发。
        for offset in STREAM_INITIAL_BATCH_SIZE
            ..STREAM_INITIAL_BATCH_SIZE + STREAM_BATCH_SIZE - 1
        {
            emit(&mut batcher, offset);
        }
        assert!(rx.try_recv().is_err());

        emit(&mut batcher, STREAM_INITIAL_BATCH_SIZE + STREAM_BATCH_SIZE - 1);
        let event = rx.try_recv().expect("500th subsequent message must flush");
        assert_eq!(event.data["messages"].as_array().map_or(0, Vec::len), 500);
        assert_eq!(event.data["progress"], 600);

        emit(&mut batcher, STREAM_INITIAL_BATCH_SIZE + STREAM_BATCH_SIZE);
        assert!(rx.try_recv().is_err());
        batcher.flush();
        let event = rx.try_recv().expect("final partial batch must flush");
        assert_eq!(event.data["messages"].as_array().map_or(0, Vec::len), 1);
        assert_eq!(event.data["progress"], 601);
    }

    // ---------- 归并堆排序（非流式/导出） ----------

    fn heap_entry(desc: bool, ts: Option<i64>, offset: i64) -> HeapEntry {
        HeapEntry {
            desc,
            timestamp: ts,
            offset,
            part: 0,
            msg: crate::kafka::consumer::KafkaMessage::default(),
        }
    }

    #[test]
    fn test_heap_asc_order() {
        let mut heap = BinaryHeap::new();
        heap.push(heap_entry(false, Some(3), 0));
        heap.push(heap_entry(false, Some(1), 5));
        heap.push(heap_entry(false, Some(1), 2)); // 同时间戳按 offset 升序
        heap.push(heap_entry(false, None, 0));    // None 排最后
        assert_eq!(heap.pop().unwrap().offset, 2);
        assert_eq!(heap.pop().unwrap().offset, 5);
        assert_eq!(heap.pop().unwrap().timestamp, Some(3));
        assert_eq!(heap.pop().unwrap().timestamp, None);
    }

    #[test]
    fn test_heap_desc_order() {
        // desc 输出 = asc 输出的精确反转（与旧版"升序推送 + 前端 reverse"行为一致），
        // 因此 None 时间戳在降序时排最前
        let mut heap = BinaryHeap::new();
        heap.push(heap_entry(true, Some(3), 0));
        heap.push(heap_entry(true, Some(1), 5));
        heap.push(heap_entry(true, Some(1), 2)); // 同时间戳按 offset 降序
        heap.push(heap_entry(true, None, 9));    // None 反转后排最前
        assert_eq!(heap.pop().unwrap().timestamp, None);
        assert_eq!(heap.pop().unwrap().timestamp, Some(3));
        assert_eq!(heap.pop().unwrap().offset, 5);
        assert_eq!(heap.pop().unwrap().offset, 2);
    }

    #[test]
    fn test_heap_desc_is_exact_reverse_of_asc() {
        // 降序输出必须等于升序输出的反转（保证与旧 reverse 行为一致）
        let inputs = [(Some(5), 1), (Some(1), 9), (None, 3), (Some(1), 2), (Some(3), 0)];
        let asc: Vec<(Option<i64>, i64)> = {
            let mut h = BinaryHeap::new();
            for &(ts, o) in &inputs {
                h.push(heap_entry(false, ts, o));
            }
            let mut v = Vec::new();
            while let Some(e) = h.pop() {
                v.push((e.timestamp, e.offset));
            }
            v
        };
        let desc: Vec<(Option<i64>, i64)> = {
            let mut h = BinaryHeap::new();
            for &(ts, o) in &inputs {
                h.push(heap_entry(true, ts, o));
            }
            let mut v = Vec::new();
            while let Some(e) = h.pop() {
                v.push((e.timestamp, e.offset));
            }
            v
        };
        let mut asc_rev = asc.clone();
        asc_rev.reverse();
        assert_eq!(asc_rev, desc);
    }
}
