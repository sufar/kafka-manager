import { invoke, Channel } from '@tauri-apps/api/core';
import type {
  Cluster,
  CreateClusterRequest,
  UpdateClusterRequest,
  TestConnectionResponse,
  TopicListResponse,
  CreateTopicRequest,
  CreateTopicResponse,
  TopicDetailResponse,
  TopicPartitionDetail,
  BatchCreateTopicsRequest,
  BatchCreateTopicsResponse,
  BatchDeleteTopicsRequest,
  BatchDeleteTopicsResponse,
  HealthResponse,
  ApiError,
  ClusterGroup,
} from '@/types/api';

/// 流式消息事件（与后端 StreamEvent 对应，data 为结构化对象，直接使用无需 JSON.parse）
interface StreamEvent {
  event: string;
  data: any;
}

/// 关键词搜索的单批次扫描进度。
export interface MessageSearchProgress {
  scanned_messages: number;
  scanned_bytes: number;
  matched_messages: number;
  partitions_completed: number;
  partitions_total: number;
  /** 当前请求仍在等待的分区（浏览页用于显示慢分区）。 */
  waiting_partitions?: number[];
  elapsed_ms: number;
}

export type MessageSearchStopReason =
  | 'complete'
  | 'batch_complete'
  | 'message_budget'
  | 'byte_budget'
  | 'time_budget'
  | 'result_limit'
  | 'timeout'
  | 'cancelled'
  | 'client_closed';

/// complete 事件中的搜索统计均为本批次值；游标用于下一批续扫。
export interface MessageSearchCompletion extends MessageSearchProgress {
  complete: boolean;
  has_more: boolean;
  next_cursor?: unknown;
  /** 是否消费了消息或完成了 offset 窗口；空窗口推进也算有进展。 */
  made_progress: boolean;
  stop_reason: MessageSearchStopReason;
  retention_truncated: boolean;
}

export type MessageBrowseStopReason =
  | 'complete'
  | 'page_complete'
  | 'timeout'
  | 'cancelled'
  | 'client_closed';

/** 普通浏览的一页结果；失败页不返回可提交的新游标。 */
export interface MessageBrowseCompletion {
  page_complete: boolean;
  complete: boolean;
  has_more: boolean;
  next_cursor?: unknown;
  made_progress: boolean;
  partitions_completed: number;
  partitions_total: number;
  stop_reason: MessageBrowseStopReason;
  retention_truncated: boolean;
  elapsed_ms: number;
}

export interface MessagesStreamComplete {
  actual_total: number;
  search?: MessageSearchCompletion | null;
  browse?: MessageBrowseCompletion | null;
}

/// 流式查询句柄（替代原 AbortController，abort 通过 IPC 取消后端查询）
export interface StreamHandle {
  abort(): void;
}

class ApiClient {
  // 后端就绪检查（Tauri IPC 下无需等待，保留方法以兼容调用方）
  async checkBackendReady(): Promise<boolean> {
    return true;
  }

  // 取消当前的 API 请求（Tauri IPC 请求无法中途取消，保留方法以兼容调用方；
  // 流式消息查询的取消请使用 getMessagesStream 返回的 StreamHandle.abort()）
  cancelRequest() {
    // no-op
  }

  // 统一请求方法（通过 Tauri IPC 调用后端统一分发器）
  private async request<T>(method: string, body: Record<string, any>, _timeoutMs?: number): Promise<T> {
    try {
      return await invoke<T>('api_request', { method, params: body });
    } catch (e) {
      const message = typeof e === 'string' ? e : (e as { message?: string })?.message || 'Unknown error';
      throw { message, status: 0 } as ApiError;
    }
  }

  // ==================== Health ====================
  async health(): Promise<HealthResponse> {
    return this.request('health', {});
  }

  // ==================== Clusters ====================
  async getClusters(groupId?: number, search?: string): Promise<Cluster[]> {
    const params: Record<string, any> = {};
    if (groupId !== undefined) {
      params.group_id = groupId;
    }
    if (search) {
      params.search = search;
    }
    return this.request('cluster.list', params);
  }

  async getCluster(id: number): Promise<Cluster> {
    return this.request('cluster.get', { id });
  }

  async createCluster(cluster: CreateClusterRequest): Promise<Cluster> {
    return this.request('cluster.create', cluster);
  }

  async updateCluster(id: number, cluster: UpdateClusterRequest): Promise<Cluster> {
    return this.request('cluster.update', { id, ...cluster });
  }

  async deleteCluster(id: number): Promise<void> {
    return this.request('cluster.delete', { id });
  }

  async testCluster(id: number): Promise<TestConnectionResponse> {
    return this.request('cluster.test', { id });
  }

  // Test cluster connection with temporary configuration
  async testClusterConfig(config: {
    name: string;
    brokers: string;
    request_timeout_ms?: number;
    operation_timeout_ms?: number;
  }): Promise<{ success: boolean; error?: string }> {
    return this.request('cluster.test_config', config);
  }

  // ==================== Cluster Groups ====================
  async getClusterGroups(): Promise<ClusterGroup[]> {
    return this.request('cluster_group.list', {});
  }

  async getClusterGroup(id: number): Promise<ClusterGroup> {
    return this.request('cluster_group.get', { id });
  }

  async createClusterGroup(group: { name: string; description?: string | null; sort_order?: number }): Promise<ClusterGroup> {
    return this.request('cluster_group.create', group);
  }

  async updateClusterGroup(id: number, group: { name?: string; description?: string | null; sort_order?: number }): Promise<ClusterGroup> {
    return this.request('cluster_group.update', { id, ...group });
  }

  async deleteClusterGroup(id: number): Promise<void> {
    return this.request('cluster_group.delete', { id });
  }

  async getClustersInGroup(groupId: number): Promise<Cluster[]> {
    return this.request('cluster_group.clusters', { group_id: groupId });
  }

  async assignClusterToGroup(clusterId: number, groupId: number): Promise<void> {
    return this.request('cluster_group.assign_cluster', { cluster_id: clusterId, group_id: groupId });
  }

  // ==================== Topics ====================
  async getTopics(clusterId?: string): Promise<string[]> {
    const params: any = {};
    if (clusterId) {
      params.cluster_id = clusterId;
    }
    const data = await this.request<TopicListResponse>('topic.list', params);
    return data.topics;
  }

  async getTopicsWithCluster(clusterId?: string, offset?: number, limit?: number): Promise<{ topics: { name: string; cluster: string }[]; total: number; has_more: boolean }> {
    const params: any = {};
    if (clusterId) {
      params.cluster_id = clusterId;
    }
    if (offset !== undefined) {
      params.offset = offset;
    }
    if (limit !== undefined) {
      params.limit = limit;
    }
    return this.request('topic.list_with_cluster', params);
  }

  async getTopicsWithClusters(clusterIds: string[], offset?: number, limit?: number, search?: string): Promise<{ topics: { name: string; cluster: string }[]; total: number; has_more: boolean }> {
    const params: any = {};
    params.cluster_ids = clusterIds;
    if (offset !== undefined) {
      params.offset = offset;
    }
    if (limit !== undefined) {
      params.limit = limit;
    }
    if (search !== undefined && search.trim() !== '') {
      params.search = search.trim();
    }
    return this.request('topic.list_with_cluster', params);
  }

  async getTopicDetail(clusterId: string, topicName: string): Promise<TopicDetailResponse> {
    return this.request('topic.get', { cluster_id: clusterId, name: topicName });
  }

  async createTopic(clusterId: string, topic: CreateTopicRequest): Promise<CreateTopicResponse> {
    return this.request('topic.create', { cluster_id: clusterId, ...topic });
  }

  async batchCreateTopics(
    clusterId: string,
    topics: BatchCreateTopicsRequest
  ): Promise<BatchCreateTopicsResponse> {
    return this.request('topic.batch_create', { cluster_id: clusterId, ...topics });
  }

  async deleteTopic(clusterId: string, topicName: string): Promise<void> {
    return this.request('topic.delete', { cluster_id: clusterId, topic: topicName });
  }

  async batchDeleteTopics(
    clusterId: string,
    topics: BatchDeleteTopicsRequest
  ): Promise<BatchDeleteTopicsResponse> {
    return this.request('topic.batch_delete', { cluster_id: clusterId, ...topics });
  }

  async getTopicOffsets(clusterId: string, topicName: string): Promise<TopicPartitionDetail[]> {
    return this.request('topic.offsets', { cluster_id: clusterId, topic: topicName });
  }

  async addPartitions(clusterId: string, topicName: string, newPartitions: number): Promise<void> {
    return this.request('topic.partitions.add', { cluster_id: clusterId, topic: topicName, new_partitions: newPartitions });
  }

  async refreshTopics(clusterId?: string, topicName?: string): Promise<{ success: boolean; added: string[]; removed: string[]; total: number }> {
    // 如果不传 clusterId，则刷新所有集群
    // 如果传入 topicName，则只刷新该单个 topic
    const params: Record<string, any> = {};
    if (clusterId) {
      params.cluster_id = clusterId;
    }
    if (topicName) {
      params.topic_name = topicName;
    }
    return this.request('topic.refresh', params);
  }

  async getRefreshStatus(): Promise<{ refreshing_clusters: string[] }> {
    return this.request('refresh.status', {});
  }

  async cleanupOrphanTopics(): Promise<{ success: boolean; removed: [string, string][]; count: number }> {
    return this.request('topic.cleanup_orphans', {});
  }

  async getSavedTopics(clusterId: string): Promise<string[]> {
    const data = await this.request<{ topics: string[] }>('topic.saved', { cluster_id: clusterId });
    return data.topics || [];
  }

  async searchTopics(keyword?: string): Promise<{ cluster: string; topic: string }[]> {
    const params: Record<string, any> = {};
    if (keyword && keyword.trim()) {
      params.keyword = keyword.trim();
    }
    const data = await this.request<{ results: { cluster: string; topic: string }[] }>('topic.search', params);
    return data.results || [];
  }

  async getTopicCount(clusterId: string): Promise<number> {
    const data = await this.request<{ count: number }>('topic.count', { cluster_id: clusterId });
    return data.count;
  }

  async getTopicConfig(clusterId: string, topicName: string): Promise<Record<string, string>> {
    return this.request('topic.config.get', { cluster_id: clusterId, topic: topicName });
  }

  async alterTopicConfig(
    clusterId: string,
    topicName: string,
    config: Record<string, string>
  ): Promise<void> {
    return this.request('topic.config.alter', { cluster_id: clusterId, topic: topicName, config });
  }

  async updateTopicConfig(
    clusterId: string,
    topicName: string,
    config: Record<string, string>
  ): Promise<void> {
    return this.request('topic.config.alter', { cluster_id: clusterId, topic: topicName, config });
  }

  async getPartitionWatermarks(clusterId: string, topicName: string, partition: number): Promise<{ lowOffset: number; highOffset: number }> {
    return this.request('topic.partition.watermarks', { cluster_id: clusterId, topic: topicName, partition });
  }

  // ==================== Consumer Groups ====================
  /**
   * Get consumer groups list with topics information from database
   * Returns paginated results with total, offset, limit, and has_more
   */
  async getConsumerGroupsList(clusterIds?: string[], offset: number = 0, limit: number = 10000, search?: string): Promise<{
    groups: Array<{
      id: number;
      cluster_id: string;
      group_name: string;
      topics: string[];
      fetched_at: string;
    }>;
    total: number;
    offset: number;
    limit: number;
    has_more: boolean;
  }> {
    const params: any = { offset, limit };
    if (clusterIds) {
      params.cluster_ids = clusterIds;
    }
    if (search) {
      params.search = search;
    }
    return await this.request<{
      groups: Array<{
        id: number;
        cluster_id: string;
        group_name: string;
        topics: string[];
        fetched_at: string;
      }>;
      total: number;
      offset: number;
      limit: number;
      has_more: boolean;
    }>('consumer_group.list', params);
  }

  /**
   * @deprecated Use getConsumerGroupsList instead which returns paginated results
   */
  async getConsumerGroups(clusterId?: string): Promise<string[]> {
    const params: any = {};
    if (clusterId) {
      params.cluster_id = clusterId;
    }
    const data = await this.request<{ groups: string[] }>('consumer_group.list', params);
    return data.groups || [];
  }

  async getSavedConsumerGroups(clusterId: string): Promise<string[]> {
    const data = await this.request<{ groups: string[] }>('consumer_group.saved', { cluster_id: clusterId });
    return data.groups || [];
  }

  async refreshConsumerGroups(clusterId?: string, groupName?: string): Promise<{ success: boolean; added: string[]; removed: string[]; total: number }> {
    const params: Record<string, any> = {};
    if (clusterId) {
      params.cluster_id = clusterId;
    }
    if (groupName) {
      params.group_name = groupName;
    }
    return this.request('consumer_group.refresh', params);
  }

  async getConsumerGroupsByTopic(clusterId: string, topic: string): Promise<Array<{
    group: string;
    topic: string;
    partition: number;
    start_offset: number;
    end_offset: number;
    committed_offset: number;
    lag: number;
    last_commit_time: number | null;
  }>> {
    const data = await this.request<{ offsets: Array<{
      group: string;
      topic: string;
      partition: number;
      start_offset: number;
      end_offset: number;
      committed_offset: number;
      lag: number;
      last_commit_time: number | null;
    }> }>('consumer_group.list_by_topic', { cluster_id: clusterId, topic });
    return data.offsets || [];
  }

  async getConsumerGroupInfo(clusterId: string, groupName: string): Promise<{ name: string; cluster: string; topics: string[]; state: string }> {
    return this.request('consumer_group.get', { cluster_id: clusterId, group_name: groupName });
  }

  async getConsumerGroupOffsets(clusterId: string, groupName: string): Promise<Array<{
    topic: string;
    partition: number;
    start_offset: number;
    end_offset: number;
    committed_offset: number;
    lag: number;
    last_commit_time?: number | null;
  }>> {
    const data = await this.request<{ offsets: Array<{
      topic: string;
      partition: number;
      start_offset: number;
      end_offset: number;
      committed_offset: number;
      lag: number;
      last_commit_time?: number | null;
    }> }>('consumer_group.offsets', { cluster_id: clusterId, group_name: groupName });
    return data.offsets || [];
  }

  async resetConsumerGroupOffset(
    clusterId: string,
    groupName: string,
    topic: string,
    partition: number,
    resetTo: 'earliest' | 'latest' | 'offset' | 'timestamp',
    timestamp?: number,
    offset?: number
  ): Promise<void> {
    return this.request('consumer_group.reset_offset', {
      cluster_id: clusterId,
      group_name: groupName,
      topic,
      partition,
      reset_to: resetTo,
      timestamp,
      offset
    });
  }

  async deleteConsumerGroup(clusterId: string, groupName: string): Promise<void> {
    return this.request('consumer_group.delete', { cluster_id: clusterId, group: groupName });
  }

  // ==================== 消息管理 ====================
  async getMessages(clusterId: string, topic: string, params?: {
    partition?: number;
    offset?: number;
    max_messages?: number;  // 每个分区最大获取消息数（从Kafka获取的最大数量）
    order_by?: 'timestamp' | 'offset';
    sort?: 'asc' | 'desc';
    search?: string;
    search_in?: 'key' | 'value' | 'all';
    start_time?: number;
    end_time?: number;
    fetchMode?: 'oldest' | 'newest';
  }): Promise<import('@/types/api').MessageRecord[]> {
    // 后端查询总时长上限 85s（MAX_QUERY_TIME_SECS），是唯一的时间边界；
    // 前端 request() 的 _timeoutMs 参数未生效，invoke 会一直等到后端返回。
    // 主消息查询界面请使用 getMessagesStream（可取消、有进度）。
    const data = await this.request<{ messages: import('@/types/api').MessageRecord[] }>('message.list', {
      cluster_id: clusterId,
      topic,
      ...params
    });
    return data.messages;
  }

  cancelGetMessages() {
    this.cancelRequest();
  }

  /** 按 partition+offset 精确获取单条完整消息（用于查看列表中被截断的大消息） */
  async getMessage(clusterId: string, topic: string, partition: number, offset: number): Promise<import('@/types/api').MessageRecord> {
    return this.request('message.get', {
      cluster_id: clusterId,
      topic,
      partition,
      offset
    });
  }

  /**
   * 流式获取消息（通过 Tauri Channel 接收后端推送的事件）
   * @param clusterId 集群ID
   * @param topic 主题名
   * @param params 查询参数
   * @param callbacks 回调函数
   * @returns StreamHandle，调用 abort() 取消查询
   */
  getMessagesStream(
    clusterId: string,
    topic: string,
    params?: {
      partition?: number;
      partitions?: number[];
      offset?: number;
      max_messages?: number;
      order_by?: 'timestamp' | 'offset';
      sort?: 'asc' | 'desc';
      search?: string;
      search_in?: 'key' | 'value' | 'all';
      start_time?: number;
      end_time?: number;
      fetchMode?: 'oldest' | 'newest';
      browse_paged?: boolean;
      browse_cursor?: unknown;
      search_cursor?: unknown;
      scan_batch_size?: number;
      max_scan_messages?: number;
      max_results?: number;
      max_scan_bytes?: number;
      max_scan_duration_ms?: number;
    },
    callbacks?: {
      onStart?: (data: {
        partitions: number;
        total_target: number;
        has_filter?: boolean;
        search_mode?: boolean;
        browse_mode?: boolean;
        scan_target?: number | null;
      }) => void;
      onBatch?: (messages: import('@/types/api').MessageRecord[], progress: number, total: number) => void;
      onProgress?: (data: MessageSearchProgress) => void;
      /** 每页 Fetch 前的起始游标；仅用于当前页取消/失败重试。 */
      onBrowsePageStart?: (cursor: unknown) => void;
      onComplete?: (data: MessagesStreamComplete) => void;
      onError?: (error: string) => void;
    }
  ): StreamHandle {
    const requestId = `msg-${Date.now()}-${Math.random().toString(36).slice(2)}`;
    let aborted = false;
    let terminalReceived = false; // 收到 complete / error 终态事件
    let totalMessagesReceived = 0;

    const body = {
      cluster_id: clusterId,
      topic,
      ...params
    };

    const channel = new Channel<StreamEvent>();
    channel.onmessage = (evt) => {
      if (aborted) return;

      const parsed = evt.data;
      switch (evt.event) {
        case 'start':
          console.log(`[Stream Client] Start: partitions=${parsed.partitions}, total_target=${parsed.total_target}`);
          callbacks?.onStart?.(parsed);
          break;
        case 'batch':
          totalMessagesReceived += parsed.messages?.length || 0;
          callbacks?.onBatch?.(parsed.messages, parsed.progress, parsed.total);
          break;
        case 'progress':
          callbacks?.onProgress?.(parsed);
          break;
        case 'browse_page_start':
          callbacks?.onBrowsePageStart?.(parsed.cursor);
          break;
        case 'complete':
          terminalReceived = true;
          console.log(`[Stream Client] Complete: actual_total=${parsed.actual_total}`);
          callbacks?.onComplete?.(parsed);
          break;
        case 'error':
          terminalReceived = true;
          callbacks?.onError?.(parsed.error);
          break;
      }
    };

    // invoke 的 Promise 在后端事件流结束时 resolve（命令内部等待转发循环结束）
    invoke<void>('message_list_stream', { requestId, params: body, channel })
      .then(() => {
        // 流结束但未收到终态事件（异常情况），按已收到的消息数补发 complete
        if (!aborted && !terminalReceived) {
          callbacks?.onComplete?.({ actual_total: totalMessagesReceived });
        }
      })
      .catch((e) => {
        if (!aborted && !terminalReceived) {
          const message = typeof e === 'string' ? e : (e as { message?: string })?.message || 'Stream error';
          callbacks?.onError?.(message);
        }
      });

    return {
      abort: () => {
        if (aborted) return;
        aborted = true;
        invoke('cancel_message_list', { requestId }).catch((e) => {
          console.warn('[Stream Client] Failed to cancel stream:', e);
        });
      }
    };
  }

  async sendMessage(clusterId: string, topic: string, message: import('@/types/api').SendMessageRequest): Promise<import('@/types/api').SendMessageResponse> {
    return this.request('message.send', {
      cluster_id: clusterId,
      topic,
      ...message
    });
  }

  async exportMessages(clusterId: string, topic: string, params?: {
    format?: 'json' | 'csv' | 'text';
    partition?: number;
    max_messages?: number;
    search?: string;
    fetchMode?: 'oldest' | 'newest';
    start_time?: number;
    end_time?: number;
  }): Promise<{ topic: string; format: string; messages: any[]; count: number }> {
    return this.request('message.export', {
      cluster_id: clusterId,
      topic,
      partition: params?.partition,
      max_messages: params?.max_messages,
      search: params?.search,
      fetch_mode: params?.fetchMode,
      start_time: params?.start_time,
      end_time: params?.end_time,
    });
  }

  // ==================== 集群连接管理 ====================
  async getConnections(): Promise<{ cluster_id: string; status: string; error_message?: string }[]> {
    const data = await this.request<{ connections: { cluster_id: string; status: string; error_message?: string }[] }>('connection.list', {});
    return data.connections || [];
  }

  async disconnectCluster(clusterId: string): Promise<{ success: boolean; message: string }> {
    return this.request('connection.disconnect', { cluster_id: clusterId });
  }

  async reconnectCluster(clusterId: string): Promise<{ success: boolean; message: string }> {
    return this.request('connection.reconnect', { cluster_name: clusterId });
  }

  async healthCheckCluster(clusterId: string): Promise<{ cluster_id: string; healthy: boolean; status: string; error_message?: string }> {
    return this.request('connection.health_check', { cluster_id: clusterId });
  }

  // ==================== 全局设置 ====================
  async getSettings(keys?: string[]): Promise<{ key: string; value: string }[]> {
    const data = await this.request<{ settings: { key: string; value: string }[] }>('settings.get', { keys });
    return data.settings;
  }

  async updateSetting(key: string, value: string): Promise<{ key: string; value: string }> {
    return this.request('settings.update', { key, value });
  }

  // ==================== 导入导出 ====================
  async exportData(): Promise<{
    version: string;
    exported_at: string;
    cluster_groups: Array<{ name: string; description?: string | null; sort_order: number }>;
    clusters: Array<{ name: string; brokers: string; request_timeout_ms: number; operation_timeout_ms: number; group_name?: string | null }>;
    topics: Array<{ cluster_name: string; topic_name: string; partition_count: number; replication_factor: number; config: Record<string, string> }>;
    favorites: Array<{ name: string; description?: string | null; sort_order: number; items: Array<{ cluster_id: string; topic_name: string; description?: string | null; sort_order: number }> }>;
    history: Array<{ cluster_id: string; topic_name: string; viewed_at: string }>;
  }> {
    return this.request('settings.export', {});
  }

  async importData(data: {
    cluster_groups?: Array<{ name: string; description?: string | null; sort_order: number }>;
    clusters?: Array<{ name: string; brokers: string; request_timeout_ms: number; operation_timeout_ms: number; group_name?: string | null }>;
    topics?: Array<{ cluster_name: string; topic_name: string; partition_count: number; replication_factor: number; config: Record<string, string> }>;
    favorites?: Array<{ name: string; description?: string | null; sort_order: number; items: Array<{ cluster_id: string; topic_name: string; description?: string | null; sort_order: number }> }>;
    history?: Array<{ cluster_id: string; topic_name: string; viewed_at: string }>;
  }, strategy?: 'skip' | 'overwrite'): Promise<{
    cluster_groups_imported: number;
    cluster_groups_skipped: number;
    clusters_imported: number;
    clusters_skipped: number;
    topics_imported: number;
    topics_skipped: number;
    favorites_imported: number;
    favorites_skipped: number;
    history_imported: number;
    history_skipped: number;
  }> {
    return this.request('settings.import', { data, strategy: strategy || 'skip' });
  }

  // ==================== Topic 收藏 ====================
  async getFavoriteGroups(): Promise<Array<{ id: number; name: string; description?: string; sort_order: number; item_count: number; created_at: string; updated_at: string }>> {
    return this.request('favorite.group.list', {});
  }

  async createFavoriteGroup(params: { name: string; description?: string; sort_order?: number }): Promise<{ id: number; name: string; description?: string; sort_order: number; created_at: string; updated_at: string }> {
    return this.request('favorite.group.create', params);
  }

  async updateFavoriteGroup(id: number, params: { name?: string; description?: string; sort_order?: number }): Promise<{ id: number; name: string; description?: string; sort_order: number; created_at: string; updated_at: string }> {
    return this.request('favorite.group.update', { id, ...params });
  }

  async deleteFavoriteGroup(id: number): Promise<void> {
    return this.request('favorite.group.delete', { id });
  }

  async getFavorites(): Promise<Array<{ id: number; name: string; description?: string; sort_order: number; items: Array<{ id: number; group_id: number; cluster_id: string; topic_name: string; description?: string; sort_order: number; created_at: string; updated_at: string }> }>> {
    return this.request('favorite.list', {});
  }

  async createFavorite(params: { group_id: number; cluster_id: string; topic_name: string; description?: string; sort_order?: number }): Promise<{ id: number; group_id: number; cluster_id: string; topic_name: string; description?: string; sort_order: number; created_at: string; updated_at: string }> {
    return this.request('favorite.create', params);
  }

  async updateFavorite(id: number, params: { group_id?: number; description?: string; sort_order?: number }): Promise<{ id: number; group_id: number; cluster_id: string; topic_name: string; description?: string; sort_order: number; created_at: string; updated_at: string }> {
    return this.request('favorite.update', { id, ...params });
  }

  async deleteFavorite(id: number): Promise<void> {
    return this.request('favorite.delete', { id });
  }

  async checkFavorite(clusterId: string, topicName: string): Promise<boolean> {
    const data = await this.request<{ is_favorite: boolean }>('favorite.check', { cluster_id: clusterId, topic_name: topicName });
    return data.is_favorite;
  }

  async deleteFavoriteByTopic(clusterId: string, topicName: string): Promise<void> {
    return this.request('favorite.delete_by_topic', { cluster_id: clusterId, topic_name: topicName });
  }

  // ==================== JSON 高亮模板 ====================
  async getJsonHighlightTemplates(): Promise<Array<{ id: number | null; name: string; description: string; is_builtin: boolean; style_json: string; created_at: string; updated_at: string }>> {
    const data = await this.request<{ templates: Array<{ id: number | null; name: string; description: string; is_builtin: boolean; style_json: string; created_at: string; updated_at: string }> }>('json_highlight.list', {});
    return data.templates;
  }

  async getCurrentJsonHighlightTemplate(): Promise<{ name: string }> {
    return this.request('json_highlight.get_current', {});
  }

  async setCurrentJsonHighlightTemplate(name: string): Promise<{ name: string }> {
    return this.request('json_highlight.set_current', { name });
  }

  async createJsonHighlightTemplate(params: { name: string; description: string; style_json: string }): Promise<{ id: number }> {
    return this.request('json_highlight.create', params);
  }

  async updateJsonHighlightTemplate(id: number, params: { description: string; style_json: string }): Promise<{ success: boolean }> {
    return this.request('json_highlight.update', { id, ...params });
  }

  async deleteJsonHighlightTemplate(id: number): Promise<{ success: boolean }> {
    return this.request('json_highlight.delete', { id });
  }

  // ==================== Topic History ====================
  async getTopicHistory(limit?: number, offset?: number): Promise<Array<{ id: number; cluster_id: string; topic_name: string; viewed_at: string }>> {
    const params: any = {};
    if (limit !== undefined) {
      params.limit = limit;
    }
    if (offset !== undefined) {
      params.offset = offset;
    }
    const data = await this.request<{ histories: Array<{ id: number; cluster_id: string; topic_name: string; viewed_at: string }> }>('topic_history.list', params);
    return data.histories || [];
  }

  async recordTopicHistory(clusterId: string, topicName: string): Promise<{ id: number; cluster_id: string; topic_name: string; viewed_at: string }> {
    return this.request('topic_history.record', { cluster_id: clusterId, topic_name: topicName });
  }

  async deleteTopicHistory(id: number): Promise<void> {
    return this.request('topic_history.delete', { id });
  }

  async deleteTopicHistoryByTopic(clusterId: string, topicName: string): Promise<void> {
    return this.request('topic_history.delete_by_topic', { cluster_id: clusterId, topic_name: topicName });
  }

  async clearTopicHistory(): Promise<{ count: number; message: string }> {
    return this.request('topic_history.clear', {});
  }

  // ==================== Sent Message History ====================
  async getSentMessageHistory(limit?: number, offset?: number, clusterId?: string, topicName?: string): Promise<{ messages: Array<{ id: number; cluster_id: string; topic_name: string; partition: number; message_key: string | null; message_value: string; headers?: any; offset?: number; sent_at: string }> }> {
    const params: any = {};
    if (limit !== undefined) {
      params.limit = limit;
    }
    if (offset !== undefined) {
      params.offset = offset;
    }
    if (clusterId) {
      params.cluster_id = clusterId;
    }
    if (topicName) {
      params.topic_name = topicName;
    }
    return this.request('sent_message.list', params);
  }

  async recordSentMessageHistory(clusterId: string, topicName: string, partition: number, key: string | null, value: string, headers?: any, offset?: number): Promise<{ id: number; cluster_id: string; topic_name: string; partition: number; message_key: string | null; message_value: string; offset?: number; sent_at: string }> {
    return this.request('sent_message.record', { cluster_id: clusterId, topic_name: topicName, partition, key, value, headers, offset });
  }

  async deleteSentMessageHistory(id: number): Promise<void> {
    return this.request('sent_message.delete', { id });
  }

  async clearSentMessageHistory(): Promise<{ count: number; message: string }> {
    return this.request('sent_message.clear', {});
  }

  // ==================== Schema Registry ====================
  async getSchemaRegistryConfig(clusterId: string): Promise<import('@/types/api').SchemaRegistryConfig | null> {
    return this.request('schema_registry.config.get', { cluster_id: clusterId });
  }

  async saveSchemaRegistryConfig(clusterId: string, registryUrl: string, username?: string, password?: string): Promise<{ id: number; success: boolean }> {
    return this.request('schema_registry.config.save', { cluster_id: clusterId, registry_url: registryUrl, username, password });
  }

  async deleteSchemaRegistryConfig(clusterId: string): Promise<{ success: boolean }> {
    return this.request('schema_registry.config.delete', { cluster_id: clusterId });
  }

  async testSchemaRegistryConnection(registryUrl: string, username?: string, password?: string): Promise<{ success: boolean; message: string }> {
    return this.request('schema_registry.config.test', { registry_url: registryUrl, username, password });
  }

  async getSchemaSubjects(clusterId: string): Promise<string[]> {
    const data = await this.request<{ subjects: string[] }>('schema_registry.subject.list', { cluster_id: clusterId });
    return data.subjects || [];
  }

  async getSchemaVersions(clusterId: string, subject: string): Promise<number[]> {
    const data = await this.request<{ versions: number[] }>('schema_registry.version.list', { cluster_id: clusterId, subject });
    return data.versions || [];
  }

  async getSchema(clusterId: string, subject: string, version: number): Promise<import('@/types/api').SchemaInfo> {
    return this.request('schema_registry.get', { cluster_id: clusterId, subject, version });
  }

  async getLatestSchema(clusterId: string, subject: string): Promise<import('@/types/api').SchemaInfo> {
    return this.request('schema_registry.get_latest', { cluster_id: clusterId, subject });
  }

  async registerSchema(clusterId: string, subject: string, schemaJson: string, schemaType: string): Promise<{ id: number; subject: string; version: number; success: boolean }> {
    return this.request('schema_registry.register', { cluster_id: clusterId, subject, schema_json: schemaJson, schema_type: schemaType });
  }

  async testSchemaCompatibility(clusterId: string, subject: string, schemaJson: string, version: number): Promise<import('@/types/api').CompatibilityResult> {
    return this.request('schema_registry.compatibility.test', { cluster_id: clusterId, subject, schema_json: schemaJson, version });
  }

  async getCompatibilityLevel(clusterId: string, subject: string): Promise<{ compatibility_level: string }> {
    return this.request('schema_registry.compatibility.get', { cluster_id: clusterId, subject });
  }

  async setCompatibilityLevel(clusterId: string, subject: string, level: string): Promise<{ success: boolean; compatibility_level: string }> {
    return this.request('schema_registry.compatibility.set', { cluster_id: clusterId, subject, compatibility_level: level });
  }

  async getSchemasList(clusterId: string): Promise<import('@/types/api').SchemaSummary[]> {
    const data = await this.request<{ schemas: import('@/types/api').SchemaSummary[] }>('schema_registry.list', { cluster_id: clusterId });
    return data.schemas || [];
  }

  async deleteSchema(clusterId: string, subject: string): Promise<{ success: boolean; deleted_versions: number[] }> {
    return this.request('schema_registry.delete', { cluster_id: clusterId, subject });
  }

  // ==================== Telemetry ====================
  async checkTelemetryConnection(): Promise<{
    connected: boolean;
    reason?: string;
    hostname?: string;
    username?: string;
    local_ip?: string;
    app_version?: string;
    platform?: string;
    install_method?: string;
  }> {
    return this.request('telemetry.check_connection', {});
  }

  async reportTelemetry(): Promise<{
    success: boolean;
    reported?: boolean;
    reason?: string;
    hostname?: string;
    username?: string;
    local_ip?: string;
    app_version?: string;
    platform?: string;
    install_method?: string;
  }> {
    return this.request('telemetry.report', {});
  }

  async submitFeedback(feedbackContent: string): Promise<{
    success: boolean;
    feedback_id?: number;
    reason?: string;
    hostname?: string;
    username?: string;
    local_ip?: string;
    app_version?: string;
    platform?: string;
    install_method?: string;
    submitted_at?: string;
  }> {
    return this.request('telemetry.submit_feedback', { feedback_content: feedbackContent });
  }
}

// 导出单例
export const apiClient = new ApiClient();
