<template>
  <div class="message-query-tool flex-1 flex flex-col min-h-0 relative">
    <!-- 简洁搜索栏 -->
    <div class="toolbar flex flex-wrap items-center gap-1.5 p-1.5 border-b border-base-300 bg-base-100">
      <!-- 返回按钮 -->
      <button class="btn btn-ghost btn-sm p-1" :disabled="!canGoBack" :class="{ 'opacity-50 cursor-not-allowed': !canGoBack }" @click="goBack" title="返回" data-tour="messages-back">
        <svg xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="2" stroke="currentColor" class="w-4 h-4">
          <path stroke-linecap="round" stroke-linejoin="round" d="M10.5 19.5 3 12m0 0 7.5-7.5M3 12h18" />
        </svg>
      </button>

      <!-- 分区选择 -->
      <select v-model="selectedPartition" class="select select-bordered select-sm w-28" data-tour="messages-partition">
        <option value="all">{{ t.messages.allPartitions }}</option>
        <option v-for="p in partitions" :key="p" :value="p">{{ t.messages.partition }} {{ p }}</option>
      </select>

      <!-- 查询模式 -->
      <select v-model="fetchMode" class="select select-bordered select-sm w-auto" data-tour="messages-mode">
        <option value="newest">{{ t.messages.newest }}</option>
        <option value="oldest">{{ t.messages.oldest }}</option>
      </select>

      <!-- 数量 -->
      <input v-model.number="maxMessages" type="number" class="input input-bordered input-sm w-16" min="1" max="10000" :title="t.messages.maxMessages" data-tour="messages-count" />

      <!-- 高级筛选按钮 -->
      <button
        class="btn btn-sm btn-ghost gap-1"
        :class="{ 'btn-active text-primary': showTimeFilters }"
        @click="showTimeFilters = !showTimeFilters"
        :title="t.messages.timeRangeFilter"
        data-tour="messages-time-filter"
      >
        <svg xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="1.5" stroke="currentColor" class="w-4 h-4">
          <path stroke-linecap="round" stroke-linejoin="round" d="M12 6v6h4.5m4.5 0a9 9 0 11-18 0 9 9 0 0118 0Z" />
        </svg>
        <span class="hidden sm:inline">{{ t.messages.timeRange }}</span>
      </button>

      <!-- 搜索 -->
      <div class="flex-1 min-w-[120px] relative" data-tour="messages-search">
        <div class="flex items-center input input-bordered input-sm w-full p-0">
          <!-- 搜索范围选择器 -->
          <select v-model="searchIn" class="select select-ghost select-sm h-full min-h-0 w-auto rounded-r-none border-r border-base-content/20 text-xs font-medium px-2">
            <option value="all">{{ t.messages.searchInAll }}</option>
            <option value="key">{{ t.messages.searchInKey }}</option>
            <option value="value">{{ t.messages.searchInValue }}</option>
          </select>
          <!-- 搜索输入框 -->
          <input v-model="searchKeyword" type="text" class="input input-ghost input-sm flex-1 h-full min-h-0 rounded-l-none border-none focus:outline-none px-2" :placeholder="t.messages.searchPlaceholder" @keyup.enter="queryMessages" />
        </div>
        <button v-if="searchKeyword" class="absolute right-2 top-1/2 -translate-y-1/2 text-base-content/40 hover:text-base-content" :title="t.messages.closeSearch" @click="closeSearch">
          <svg xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="1.5" stroke="currentColor" class="w-4 h-4">
            <path stroke-linecap="round" stroke-linejoin="round" d="M6 18 18 6M6 6l12 12" />
          </svg>
        </button>
      </div>

      <!-- 查询按钮 -->
      <button class="btn btn-primary btn-sm" :class="{ 'loading': loading }" :disabled="!canQuery || loading" @click="queryMessages" data-tour="messages-query">
        <svg xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="1.5" stroke="currentColor" class="w-4 h-4">
          <path stroke-linecap="round" stroke-linejoin="round" d="m21 21-5.197-5.197m0 0A7.5 7.5 0 1 0 5.196 5.196a7.5 7.5 0 0 0 10.607 10.607Z" />
        </svg>
      </button>

      <!-- 停止按钮 -->
      <button v-if="loading" class="btn btn-error btn-sm" @click="stopQuery">
        <svg xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="1.5" stroke="currentColor" class="w-4 h-4">
          <path stroke-linecap="round" stroke-linejoin="round" d="M6 18L18 6M6 6l12 12" />
        </svg>
      </button>

      <!-- 发送消息 -->
      <button class="btn btn-ghost btn-sm" @click="openSendModal" :title="t.messages.sendMessage" data-tour="messages-send">
        <svg xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="1.5" stroke="currentColor" class="w-4 h-4">
          <path stroke-linecap="round" stroke-linejoin="round" d="M6 12L3.269 3.126A59.768 59.768 0 0121.485 12 59.77 59.77 0 013.27 20.876L5.999 12zm0 0h7.5" />
        </svg>
      </button>

    </div>

    <!-- 时间范围筛选面板 -->
    <div v-if="showTimeFilters" class="time-filters flex flex-wrap items-center gap-2 px-3 py-2 border-b border-base-300 bg-base-200/50 animate-fadeIn" data-tour="messages-time-presets">
      <div class="flex items-center gap-1.5">
        <span class="text-xs font-medium text-base-content/70">{{ t.messages.startTime }}:</span>
        <input
          v-model="filters.startTime"
          type="text"
          class="input input-bordered input-sm w-48 font-mono text-xs"
          placeholder="YYYY-MM-DD HH:mm:ss"
          @blur="formatDateTime('startTime')"
        />
      </div>
      <div class="flex items-center gap-1.5">
        <span class="text-xs font-medium text-base-content/70">{{ t.messages.endTime }}:</span>
        <input
          v-model="filters.endTime"
          type="text"
          class="input input-bordered input-sm w-48 font-mono text-xs"
          placeholder="YYYY-MM-DD HH:mm:ss"
          @blur="formatDateTime('endTime')"
        />
      </div>
      <!-- 快捷按钮 -->
      <div class="flex items-center gap-0.5 ml-1">
        <button class="btn btn-ghost btn-xs" @click="setPresetTime(5)" :title="t.messages.recent5Minutes">5 {{ t.messages.minutes }}</button>
        <button class="btn btn-ghost btn-xs" @click="setPresetTime(15)" :title="t.messages.recent15Minutes">15 {{ t.messages.minutes }}</button>
        <button class="btn btn-ghost btn-xs" @click="setPresetTime(30)" :title="t.messages.recent30Minutes">30 {{ t.messages.minutes }}</button>
        <button class="btn btn-ghost btn-xs" @click="setPresetTime(60)" :title="t.messages.recent1Hour">1 {{ t.messages.hour }}</button>
        <button class="btn btn-ghost btn-xs" @click="setPresetTime(24 * 60)" :title="t.messages.recent1Day">1 {{ t.messages.day }}</button>
      </div>
      <button
        class="btn btn-ghost btn-xs gap-1"
        @click="clearTimeFilters"
        :disabled="!filters.startTime && !filters.endTime"
      >
        <svg xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="1.5" stroke="currentColor" class="w-3 h-3">
          <path stroke-linecap="round" stroke-linejoin="round" d="M6 18L18 6M6 6l12 12" />
        </svg>
        {{ t.messages.clear }}
      </button>
    </div>

    <!-- 关键词搜索：明确的续扫、全范围扫描入口及跨批次进度 -->
    <div v-if="searchKeyword.trim() || searchSession" class="px-3 py-1.5 border-b border-base-300 bg-base-100 text-xs space-y-1">
      <div class="flex flex-wrap items-center gap-1.5">
        <button
          v-if="searchSession?.hasMore"
          class="btn btn-outline btn-xs"
          :disabled="!canContinueSearch"
          @click="continueSearchManually"
        >
          {{ continueSearchLabel }}
        </button>
        <button
          class="btn btn-primary btn-outline btn-xs"
          :disabled="!canScanAll"
          @click="scanAllMessages"
        >
          {{ fullScanUsesTimeRange ? t.messages.scanSelectedRange : t.messages.scanAllRetained }}
        </button>
        <button
          class="btn btn-ghost btn-xs"
          :disabled="loading || !canQuery || !searchKeyword.trim()"
          :title="t.messages.timeRangeFilter"
          @click="showTimeFilters = true"
        >
          {{ t.messages.searchByTimeRange }}
        </button>
        <span v-if="searchSession?.stopReason === 'result_limit'" class="text-warning">
          {{ t.messages.searchResultLimitReached }}
        </span>
        <span v-else-if="searchSession?.stopReason === 'timeout'" class="text-warning">
          {{ t.messages.searchTimeoutPaused }}
        </span>
        <span v-else-if="loading && searchSession?.idleBatches" class="text-info">
          {{ t.messages.searchWaitingForMessages }}
        </span>
        <span v-else-if="searchSession?.complete" class="text-success">
          {{ t.messages.searchRangeComplete }}
        </span>
        <button
          class="btn btn-ghost btn-xs btn-circle ml-auto flex-shrink-0"
          :title="t.messages.closeSearch"
          :aria-label="t.messages.closeSearch"
          @click="closeSearch"
        >
          <svg xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="1.5" stroke="currentColor" class="w-3.5 h-3.5">
            <path stroke-linecap="round" stroke-linejoin="round" d="M6 18 18 6M6 6l12 12" />
          </svg>
        </button>
      </div>

      <template v-if="searchSession">
        <div class="flex flex-wrap items-center gap-x-3 gap-y-1 text-base-content/70">
          <span>{{ t.messages.searchFound }} <strong class="text-success">{{ searchStats.found.toLocaleString() }}</strong></span>
          <span>{{ t.messages.searchScanned }} <strong>{{ searchStats.scannedMessages.toLocaleString() }}</strong></span>
          <span>{{ t.messages.searchScannedBytes }} <strong>{{ formatScannedBytes(searchStats.scannedBytes) }}</strong></span>
          <span>{{ t.messages.searchPartitionsCompleted }} <strong>{{ searchStats.partitionsCompleted }}/{{ searchStats.partitionsTotal }}</strong></span>
          <span v-if="loading && searchScanTarget > 0" class="text-info">
            {{ t.messages.searchBatchProgress }} {{ currentSearchProgress.scanned_messages.toLocaleString() }}/{{ searchScanTarget.toLocaleString() }}
          </span>
        </div>
        <div v-if="loading && searchScanTarget > 0" class="w-full bg-base-300 rounded-full h-1 overflow-hidden">
          <div class="bg-info h-full rounded-full transition-all duration-200" :style="{ width: searchBatchPercent + '%' }"></div>
        </div>
        <div v-if="!searchSessionMatchesInputs" class="text-warning">
          {{ t.messages.searchConditionsChanged }}
        </div>
        <div v-if="!searchSession.complete" class="text-warning/90">
          {{ t.messages.searchPartialHint }}
        </div>
        <div v-if="searchSession.retentionTruncated" class="text-warning">
          {{ t.messages.searchRetentionTruncated }}
        </div>
      </template>
    </div>

    <!-- 普通浏览：首屏后自动逐页加载；每页独立超时，可停止并从当前游标重试。 -->
    <div v-if="browseSession && !searchKeyword.trim()" class="px-3 py-1.5 border-b border-base-300 bg-base-100 text-xs space-y-1">
      <div class="flex flex-wrap items-center gap-x-3 gap-y-1">
        <strong>{{ browsePageLabel }}</strong>
        <span :class="browseSession.status === 'failed' ? 'text-warning' : browseSession.status === 'complete' ? 'text-success' : 'text-info'">
          {{ browseStatusText }}
        </span>
        <span v-if="loading">
          {{ t.messages.browsePageProgress }}
          <strong>{{ browsePageReceived.toLocaleString() }}</strong>
          <template v-if="streamingProgress.total > 0"> / {{ streamingProgress.total.toLocaleString() }}</template>
        </span>
        <span>
          {{ t.messages.browseLoaded }} <strong class="text-success">{{ messages.length.toLocaleString() }}</strong>
        </span>
        <span v-if="loading && browseWaitingPartitions.length > 0" class="text-warning">
          {{ t.messages.browseWaitingPartitions }}: {{ browseWaitingPartitions.join(', ') }}
        </span>
        <button
          v-if="!loading && browseSession.hasMore"
          class="btn btn-outline btn-xs"
          :disabled="!canResumeBrowse"
          @click="resumeBrowse"
        >
          {{ browseSession.status === 'failed' ? t.messages.retryCurrentPage : t.messages.resumeBrowse }}
        </button>
      </div>
      <div v-if="!browseSessionMatchesInputs" class="text-warning">
        {{ t.messages.browseConditionsChanged }}
      </div>
      <div v-if="browseSession.retentionTruncated" class="text-warning">
        {{ t.messages.browseRetentionTruncated }}
      </div>
    </div>

    <!-- 状态栏 -->
    <div class="status-bar flex items-center justify-between px-3 py-1 text-xs border-b border-base-300 bg-base-200/50">
      <div class="flex items-center gap-2">
        <span v-if="selectedTopic" class="text-base-content/70 flex items-center gap-1">
          {{ t.messages.topicLabel }}:
          <span class="font-mono font-bold text-primary relative group cursor-help">
            {{ selectedTopic }}
            <span class="invisible group-hover:visible absolute top-full left-0 mt-1 px-2 py-1 bg-base-300 text-base-content text-xs rounded whitespace-nowrap z-50">
              {{ t.clusters.clusters }}: {{ props.cluster || selectedCluster }}
            </span>
          </span>
          <FavoriteButton
            v-if="props.cluster && selectedTopic"
            :cluster-id="props.cluster"
            :topic-name="selectedTopic"
            :t="t"
          />
        </span>
        <!-- 流式进度指示器 -->
        <span v-if="streamingProgress.isStreaming" class="flex items-center gap-1.5 text-info">
          <span class="loading loading-spinner loading-xs"></span>
          <span>{{ t.messages.receiving }} {{ streamingProgress.received.toLocaleString() }}</span>
          <span v-if="!streamingProgress.filtered && streamingProgress.total > 0">/ {{ streamingProgress.total.toLocaleString() }}</span>
        </span>
        <span v-else-if="lastQueryTime > 0" class="text-base-content/70">
          {{ t.messages.elapsedTime }}: <span class="font-mono font-bold">{{ lastQueryTime }}ms</span>
        </span>
        <span v-if="messages.length > 0" class="text-base-content/70">
          {{ t.messages.totalMessages }} <span class="font-mono font-bold text-success">{{ messages.length.toLocaleString() }}</span> {{ t.messages.messages }}
        </span>
        <div class="flex items-center gap-0.5">
          <!-- 导出提示 -->
          <span v-if="messages.length > 0" class="tooltip tooltip-right" :data-tip="t.messages.exportTip">
            <button class="btn btn-ghost btn-xs btn-circle">
              <svg xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="1.5" stroke="currentColor" class="w-3 h-3">
                <path stroke-linecap="round" stroke-linejoin="round" d="M11.25 11.25l.041-.02a.75.75 0 011.063.852l-.708 2.836a.75.75 0 001.063.853l.041-.021M21 12a9 9 0 11-18 0 9 9 0 0118 0zm-9-3.75h.008v.008H12V8.25z" />
              </svg>
            </button>
          </span>
          <!-- 导出消息 -->
          <button class="btn btn-ghost btn-xs" :disabled="messages.length === 0" @click="exportMessages" :title="t.messages.exportMessages" data-tour="messages-export">
            <svg xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="1.5" stroke="currentColor" class="w-3 h-3">
              <path stroke-linecap="round" stroke-linejoin="round" d="M3 16.5v2.25A2.25 2.25 0 0 0 5.25 21h13.5A2.25 2.25 0 0 0 21 18.75V16.5M16.5 12 12 16.5m0 0L7.5 12m4.5 4.5V3" />
            </svg>
          </button>
          <!-- 发送历史 -->
          <button class="btn btn-ghost btn-xs" :disabled="!selectedCluster || !selectedTopic" :title="t.sentMessageHistory?.title || '发送历史'" @click="toggleHistory" data-tour="messages-history">
            <svg xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="1.5" stroke="currentColor" class="w-3 h-3">
              <path stroke-linecap="round" stroke-linejoin="round" d="M12 6v6h4.5m4.5 0a9 9 0 11-18 0 9 9 0 0118 0Z" />
            </svg>
          </button>
          <!-- 消费者组 -->
          <button class="btn btn-ghost btn-xs" :disabled="!selectedCluster || !selectedTopic" :title="t.topicConsumerGroups?.title || '消费者组'" @click="viewTopicConsumerGroups" data-tour="messages-consumer-groups">
            <svg xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="1.5" stroke="currentColor" class="w-3 h-3">
              <path stroke-linecap="round" stroke-linejoin="round" d="M18 18.75a.75.75 0 0 0 .75-.75c0-.178-.012-.355-.036-.528A9.75 9.75 0 0 0 12 3.75c-1.324 0-2.595.274-3.75.772V18h9.75ZM12 2.25c-2.485 0-4.856.488-7.062 1.38a.75.75 0 0 0-.447.932l.958 3.758a.75.75 0 0 0 .973.536 8.25 8.25 0 0 1 10.572 0 .75.75 0 0 0 .973-.536l.958-3.758a.75.75 0 0 0-.447-.932A18.25 18.25 0 0 0 12 2.25Z" />
            </svg>
          </button>
          <!-- 删除主题 -->
          <button class="btn btn-ghost btn-xs text-error" :disabled="!selectedCluster || !selectedTopic" :title="t.messages?.deleteTopic || '删除主题'" @click="handleDeleteTopic" data-tour="messages-delete-topic">
            <svg xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="1.5" stroke="currentColor" class="w-3 h-3">
              <path stroke-linecap="round" stroke-linejoin="round" d="m14.74 9-.346 9m-4.788 0L9.26 9m9.968-3.21c.342.052.682.107 1.022.166m-1.022-.165L18.16 19.673a2.25 2.25 0 0 1-2.244 2.077H8.084a2.25 2.25 0 0 1-2.244-2.077L4.772 5.79m14.456 0a48.108 48.108 0 0 0-3.478-.397m-12 .562c.34-.059.68-.114 1.022-.165m0 0a48.11 48.11 0 0 1 3.478-.397m7.5 0v-.916c0-1.18-.91-2.164-2.09-2.201a51.964 51.964 0 0 0-3.32 0c-1.18.037-2.09 1.022-2.09 2.201v.916m7.5 0a48.667 48.667 0 0 0-7.5 0" />
            </svg>
          </button>
        </div>
        <span v-if="error" class="text-error">{{ error }}</span>
      </div>
      <!-- 流式进度条 -->
      <div v-if="streamingProgress.isStreaming && !streamingProgress.filtered && streamingProgress.total > 0" class="flex-1 mx-4 hidden md:block">
        <div class="w-full bg-base-300 rounded-full h-1.5 overflow-hidden">
          <div
            class="bg-info h-full rounded-full transition-all duration-300"
            :style="{ width: Math.min((streamingProgress.received / streamingProgress.total) * 100, 100) + '%' }"
          ></div>
        </div>
      </div>
    </div>

    <!-- 消息列表 -->
    <div class="flex-1 overflow-hidden bg-base-100 relative">
      <!-- 加载中状态 -->
      <div v-if="loading && messages.length === 0" class="absolute inset-0 flex items-center justify-center text-base-content/60 pointer-events-none z-10">
        <div class="text-center">
          <span class="loading loading-spinner loading-lg text-primary"></span>
          <p class="text-sm mt-2">{{ t.messages.loading }}</p>
        </div>
      </div>

      <!-- Desktop Table with Virtual Scroll -->
      <div class="hidden md:flex md:flex-col h-full">
        <!-- Table Header -->
        <div class="flex bg-base-200 px-2 py-0.5 text-[10px] font-semibold w-full" data-tour="messages-table-header">
          <div class="flex-shrink-0 flex items-center gap-1 cursor-pointer hover:text-primary transition-colors whitespace-nowrap overflow-hidden"
            :style="{ width: columnWidths.partition + 'px' }"
            @click="togglePartitionSort">
            {{ t.messages.partitionLabel2 }}
            <svg v-if="partitionSort === 'asc'" xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="1.5" stroke="currentColor" class="w-3 h-3">
              <path stroke-linecap="round" stroke-linejoin="round" d="M4.5 15.75l7.5-7.5 7.5 7.5" />
            </svg>
            <svg v-else-if="partitionSort === 'desc'" xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="1.5" stroke="currentColor" class="w-3 h-3">
              <path stroke-linecap="round" stroke-linejoin="round" d="M19.5 8.25l-7.5 7.5-7.5-7.5" />
            </svg>
            <svg v-else xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="1.5" stroke="currentColor" class="w-3 h-3 opacity-30">
              <path stroke-linecap="round" stroke-linejoin="round" d="M8.25 15L12 18.75 15.75 15m-7.5-6L12 5.25 15.75 9" />
            </svg>
          </div>
          <div
            class="resizer w-1 cursor-col-resize bg-base-content/10 hover:bg-primary/40 transition-colors rounded-sm"
            @mousedown="startColumnResize('partition', $event)"
          ></div>
          <div class="flex-shrink-0 flex items-center gap-1 cursor-pointer hover:text-primary transition-colors whitespace-nowrap overflow-hidden"
            :style="{ width: columnWidths.offset + 'px' }"
            @click="toggleOffsetSort">
            {{ t.messages.offsetLabel }}
            <svg v-if="offsetSort === 'asc'" xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="1.5" stroke="currentColor" class="w-3 h-3">
              <path stroke-linecap="round" stroke-linejoin="round" d="M4.5 15.75l7.5-7.5 7.5 7.5" />
            </svg>
            <svg v-else-if="offsetSort === 'desc'" xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="1.5" stroke="currentColor" class="w-3 h-3">
              <path stroke-linecap="round" stroke-linejoin="round" d="M19.5 8.25l-7.5 7.5-7.5-7.5" />
            </svg>
            <svg v-else xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="1.5" stroke="currentColor" class="w-3 h-3 opacity-30">
              <path stroke-linecap="round" stroke-linejoin="round" d="M8.25 15L12 18.75 15.75 15m-7.5-6L12 5.25 15.75 9" />
            </svg>
          </div>
          <div
            class="resizer w-1 cursor-col-resize bg-base-content/10 hover:bg-primary/40 transition-colors rounded-sm"
            @mousedown="startColumnResize('offset', $event)"
          ></div>
          <div class="flex-shrink-0 flex items-center gap-1 cursor-pointer hover:text-primary transition-colors whitespace-nowrap overflow-hidden"
            :style="{ width: columnWidths.timestamp + 'px' }"
            @click="toggleTimestampSort">
            {{ t.messages.timestampLabel }}
            <svg v-if="timestampSort === 'asc'" xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="1.5" stroke="currentColor" class="w-3 h-3">
              <path stroke-linecap="round" stroke-linejoin="round" d="M4.5 15.75l7.5-7.5 7.5 7.5" />
            </svg>
            <svg v-else-if="timestampSort === 'desc'" xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="1.5" stroke="currentColor" class="w-3 h-3">
              <path stroke-linecap="round" stroke-linejoin="round" d="M19.5 8.25l-7.5 7.5-7.5-7.5" />
            </svg>
            <svg v-else xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="1.5" stroke="currentColor" class="w-3 h-3 opacity-30">
              <path stroke-linecap="round" stroke-linejoin="round" d="M8.25 15L12 18.75 15.75 15m-7.5-6L12 5.25 15.75 9" />
            </svg>
          </div>
          <div
            class="resizer w-1 cursor-col-resize bg-base-content/10 hover:bg-primary/40 transition-colors rounded-sm"
            @mousedown="startColumnResize('timestamp', $event)"
          ></div>
          <div class="flex-shrink-0 flex items-center gap-1 cursor-pointer hover:text-primary transition-colors whitespace-nowrap overflow-hidden"
            :style="{ width: columnWidths.key + 'px' }"
            @click="toggleKeySort">
            {{ t.messages.key }}
            <svg v-if="keySort === 'asc'" xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="1.5" stroke="currentColor" class="w-3 h-3">
              <path stroke-linecap="round" stroke-linejoin="round" d="M4.5 15.75l7.5-7.5 7.5 7.5" />
            </svg>
            <svg v-else-if="keySort === 'desc'" xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="1.5" stroke="currentColor" class="w-3 h-3">
              <path stroke-linecap="round" stroke-linejoin="round" d="M19.5 8.25l-7.5 7.5-7.5-7.5" />
            </svg>
            <svg v-else xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="1.5" stroke="currentColor" class="w-3 h-3 opacity-30">
              <path stroke-linecap="round" stroke-linejoin="round" d="M8.25 15L12 18.75 15.75 15m-7.5-6L12 5.25 15.75 9" />
            </svg>
          </div>
          <div class="resizer w-1 cursor-col-resize bg-base-content/10 hover:bg-primary/40 transition-colors rounded-sm"
            @mousedown="startColumnResize('key', $event)"
          ></div>
          <div class="flex-1 whitespace-nowrap overflow-hidden" :style="{ minWidth: columnWidths.value + 'px' }">{{ t.messages.value }}</div>
          <div class="flex-shrink-0 text-center whitespace-nowrap overflow-hidden" :style="{ width: columnWidths.actions + 'px' }">{{ t.messages.actions }}</div>
          <div
            class="resizer w-1 cursor-col-resize bg-base-content/10 hover:bg-primary/40 transition-colors rounded-sm"
            @mousedown="startColumnResize('actions', $event)"
          ></div>
        </div>
        <!-- Virtual Scroll List -->
        <RecycleScroller
          v-if="sortedMessages.length > 0"
          ref="scrollerRef"
          class="flex-1 overflow-auto w-full"
          :items="sortedMessages"
          :item-size="24"
          key-field="uid"
          :buffer-size="5"
          v-slot="{ item }"
        >
          <div
            class="flex items-center px-2 py-0.5 border-b border-base-200/30 cursor-pointer w-full"
            :class="[
              selectedMessage?.p === getMsgPartition(item) && selectedMessage?.o === getMsgOffset(item)
                ? 'bg-primary/30 border-l-2 border-l-primary shadow-sm'
                : 'hover:bg-base-200/50'
            ]"
            style="height: 24px;"
            @click="selectedMessage = (item as any)"
            data-tour="messages-table-row"
          >
            <div class="flex-shrink-0 text-[10px]" :style="{ width: columnWidths.partition + 'px' }">
              <span class="badge badge-ghost badge-xs scale-90">{{ getMsgPartition(item) }}</span>
            </div>
            <div class="flex-shrink-0 text-[10px] font-mono" :style="{ width: columnWidths.offset + 'px' }">{{ getMsgOffset(item) }}</div>
            <div class="flex-shrink-0 text-[10px] whitespace-nowrap" :style="{ width: columnWidths.timestamp + 'px' }">{{ formatTime(getMsgTimestamp(item)) }}</div>
            <div class="flex-shrink-0 text-[10px] font-mono truncate" :style="{ width: columnWidths.key + 'px' }">{{ getMsgKey(item) || '-' }}</div>
            <div class="flex-1 text-[10px] font-mono truncate pr-2" style="min-width: 0;" :title="getMsgValue(item) || ''">{{ getMsgValue(item) }}</div>
            <div class="flex-shrink-0 text-[10px] flex items-center justify-center" :style="{ width: columnWidths.actions + 'px' }">
              <button class="btn btn-ghost btn-xs px-1 min-h-[18px] h-[18px]" @click.stop="copyMessageValue(item as any)" :title="t.messages.copyValue">
                <svg xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="1.5" stroke="currentColor" class="w-3 h-3">
                  <path stroke-linecap="round" stroke-linejoin="round" d="M15.666 3.888A2.25 2.25 0 0 0 13.5 2.25h-3c-1.03 0-1.9.693-2.166 1.638m7.332 0c.055.194.084.4.084.612v0a.75.75 0 0 1-.75.75H9a.75.75 0 0 1-.75-.75v0c0-.212.03-.418.084-.612m7.332 0c.646.049 1.288.11 1.927.184 1.1.128 1.907 1.077 1.907 2.185V19.5a2.25 2.25 0 0 1-2.25 2.25H6.75A2.25 2.25 0 0 1 4.5 19.5V6.257c0-1.108.806-2.057 1.907-2.185a48.208 48.208 0 0 1 1.927-.184" />
                </svg>
              </button>
            </div>
          </div>
        </RecycleScroller>
        <div v-if="sortedMessages.length === 0 && !loading" class="flex-1 flex flex-col items-center justify-center text-base-content/50">
          <svg xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="1.5" stroke="currentColor" class="w-8 h-8 opacity-50 mb-2">
            <path stroke-linecap="round" stroke-linejoin="round" d="M20.25 6.375c0 2.278-3.694 4.125-8.25 4.125S3.75 8.653 3.75 6.375m16.5 0c0-2.278-3.694-4.125-8.25-4.125S3.75 4.097 3.75 6.375m16.5 0v11.25c0 2.278-3.694 4.125-8.25 4.125s-8.25-1.847-8.25-4.125V6.375m16.5 0v3.75m-16.5-3.75v3.75m16.5 0v3.75C20.25 16.153 16.556 18 12 18s-8.25-1.847-8.25-4.125v-3.75m16.5 0c0 2.278-3.694-4.125-8.25-4.125s-8.25-1.847-8.25-4.125" />
          </svg>
          <span>{{ emptyMessagesText }}</span>
        </div>
      </div>

      <!-- Mobile Card View with Virtual Scroll -->
      <div class="md:hidden flex flex-col h-full">
        <RecycleScroller
          v-if="sortedMessages.length > 0"
          ref="scrollerRefMobile"
          class="flex-1 overflow-auto p-2 pb-20"
          :items="sortedMessages"
          :item-size="76"
          key-field="uid"
          :buffer-size="5"
          v-slot="{ item }"
        >
          <div
            class="card bg-base-100 border border-base-200 p-2 shadow-sm mb-0 cursor-pointer"
            :class="{ 'border-l-2 border-l-primary shadow-primary/30 ring-1 ring-primary/20': selectedMessage?.p === getMsgPartition(item) && selectedMessage?.o === getMsgOffset(item) }"
            @click="selectedMessage = (item as any)"
          >
            <div class="flex items-center justify-between mb-1">
              <div class="flex items-center gap-2">
                <span class="badge badge-ghost badge-xs">P{{ getMsgPartition(item) }}</span>
                <span class="text-xs font-mono text-base-content/70">#{{ getMsgOffset(item) }}</span>
              </div>
              <span class="text-[10px] whitespace-nowrap">{{ formatTime(getMsgTimestamp(item)) }}</span>
            </div>
            <div class="h-4 mb-1 overflow-hidden">
              <div v-if="getMsgKey(item)" class="text-[10px] font-mono text-secondary truncate">
                <span class="opacity-60">{{ t.messages.key }}:</span> {{ getMsgKey(item) }}
              </div>
            </div>
            <div class="text-[10px] font-mono truncate text-base-content/80">
              {{ truncate(getMsgValue(item), 100) }}
            </div>
          </div>
        </RecycleScroller>
        <div v-if="sortedMessages.length === 0 && !loading" class="flex-1 flex flex-col items-center justify-center text-base-content/50 p-2">
          <svg xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="1.5" stroke="currentColor" class="w-8 h-8 opacity-50 mb-2">
            <path stroke-linecap="round" stroke-linejoin="round" d="M20.25 6.375c0 2.278-3.694 4.125-8.25 4.125S3.75 8.653 3.75 6.375m16.5 0c0-2.278-3.694-4.125-8.25-4.125S3.75 4.097 3.75 6.375m16.5 0v11.25c0 2.278-3.694 4.125-8.25 4.125s-8.25-1.847-8.25-4.125V6.375m16.5 0v3.75m-16.5-3.75v3.75m16.5 0v3.75C20.25 16.153 16.556 18 12 18s-8.25-1.847-8.25-4.125v-3.75m16.5 0c0 2.278-3.694-4.125-8.25-4.125s-8.25-1.847-8.25-4.125" />
          </svg>
          <span>{{ emptyMessagesText }}</span>
        </div>
      </div>
    </div>

    <!-- Detail Panel (Sticky at bottom with resize handle) -->
    <div
      v-if="selectedMessage"
      class="detail-panel border-t border-base-300 bg-base-200/30 flex flex-col"
      :style="{ height: panelHeight + 'px' }"
      tabindex="-1"
      @keydown.ctrl.a.prevent="handleSelectAll"
      @keydown.meta.a.prevent="handleSelectAll"
      @keydown.ctrl.f.prevent="handleDetailSearch"
      @keydown.meta.f.prevent="handleDetailSearch"
      data-tour="messages-detail-panel"
    >
      <!-- Search Bar -->
      <div v-if="detailSearchActive" class="flex items-center gap-1 px-2 py-1 bg-base-100 border-b border-base-200">
        <svg xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="1.5" stroke="currentColor" class="w-3.5 h-3.5 text-base-content/40 flex-shrink-0">
          <path stroke-linecap="round" stroke-linejoin="round" d="m21 21-5.197-5.197m0 0A7.5 7.5 0 1 0 5.196 5.196a7.5 7.5 0 0 0 10.607 10.607Z" />
        </svg>
        <input
          ref="detailSearchInputRef"
          v-model="detailSearchQuery"
          type="text"
          class="input input-bordered input-xs flex-1 min-w-0"
          placeholder="搜索详情内容..."
          @input="updateDetailSearch"
          @keydown.escape="closeDetailSearch"
        />
        <span v-if="detailSearchQuery && detailMatchCount > 0" class="text-[10px] text-base-content/50 flex-shrink-0 whitespace-nowrap">
          {{ detailMatchIndex }}/{{ detailMatchCount }}
        </span>
        <span v-else-if="detailSearchQuery && detailMatchCount === 0" class="text-[10px] text-error flex-shrink-0">0 匹配</span>
        <button v-if="detailSearchQuery && detailMatchCount > 0" class="btn btn-ghost btn-xs px-1 min-h-[18px] h-[18px]" @click="detailSearchPrev" title="上一个">
          <svg xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="2" stroke="currentColor" class="w-3 h-3">
            <path stroke-linecap="round" stroke-linejoin="round" d="M4.5 15.75l7.5-7.5 7.5 7.5" />
          </svg>
        </button>
        <button v-if="detailSearchQuery && detailMatchCount > 0" class="btn btn-ghost btn-xs px-1 min-h-[18px] h-[18px]" @click="detailSearchNext" title="下一个">
          <svg xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="2" stroke="currentColor" class="w-3 h-3">
            <path stroke-linecap="round" stroke-linejoin="round" d="M19.5 8.25l-7.5 7.5-7.5-7.5" />
          </svg>
        </button>
        <button class="btn btn-ghost btn-xs px-1 min-h-[18px] h-[18px]" @click="closeDetailSearch" title="关闭">
          <svg xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="1.5" stroke="currentColor" class="w-3 h-3">
            <path stroke-linecap="round" stroke-linejoin="round" d="M6 18 18 6M6 6l12 12" />
          </svg>
        </button>
      </div>
      <!-- Resize Handle -->
      <div class="resize-handle h-1 cursor-row-resize bg-base-300 hover:bg-primary/50 transition-colors flex items-center justify-center" @mousedown="startResize">
        <div class="w-8 h-0.5 bg-base-content/20 rounded-full"></div>
      </div>
      <div class="flex-1 overflow-hidden p-2">
        <div class="flex items-center justify-between mb-1.5 pb-1 border-b border-base-content/10">
          <div class="flex items-center gap-2 flex-wrap">
            <h4 class="text-xs font-bold">{{ t.messages.messageDetail }}</h4>
            <span class="text-[10px] text-base-content/50">{{ t.messages.partition }}: <span class="font-mono">{{ selectedMessage.p }}</span></span>
            <span class="text-[10px] text-base-content/50">{{ t.messages.offset }}: <span class="font-mono">{{ selectedMessage.o }}</span></span>
            <span class="text-[10px]">{{ formatTime(selectedMessage.ts) }}</span>
          </div>
          <div class="flex items-center gap-1">
            <button class="btn btn-ghost btn-xs px-1" @click="selectedMessage = null">{{ t.messages.close }}</button>
          </div>
        </div>
        <div ref="detailContentRef" class="space-y-1.5 text-[10px] h-[calc(100%-32px)] overflow-auto flex flex-col">
          <div v-if="selectedMessage.k" class="mb-1">
            <div class="flex items-center justify-between mb-0.5">
              <div class="text-base-content/50 text-[10px] font-semibold">{{ t.messages.key }}:</div>
              <button class="btn btn-ghost btn-xs px-1 min-h-[18px] h-[18px]" @click="copyKey" :title="t.messages.copyKey">
                <svg xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="1.5" stroke="currentColor" class="w-3 h-3">
                  <path stroke-linecap="round" stroke-linejoin="round" d="M15.666 3.888A2.25 2.25 0 0 0 13.5 2.25h-3c-1.03 0-1.9.693-2.166 1.638m7.332 0c.055.194.084.4.084.612v0a.75.75 0 0 1-.75.75H9a.75.75 0 0 1-.75-.75v0c0-.212.03-.418.084-.612m7.332 0c.646.049 1.288.11 1.927.184 1.1.128 1.907 1.077 1.907 2.185V19.5a2.25 2.25 0 0 1-2.25 2.25H6.75A2.25 2.25 0 0 1 4.5 19.5V6.257c0-1.108.806-2.057 1.907-2.185a48.208 48.208 0 0 1 1.927-.184" />
                </svg>
              </button>
            </div>
            <div ref="keyPreRef" class="bg-base-100 p-1 rounded text-[10px] font-mono border border-base-content/5 truncate">{{ selectedMessage.k }}</div>
          </div>
          <div class="flex flex-col flex-1">
            <div class="flex items-center justify-between mb-0.5">
              <div class="text-base-content/50 text-[10px] font-semibold flex items-center gap-1">
                {{ t.messages.value }}:
                <select v-model="valueViewFormat" class="select select-bordered select-xs scale-90 origin-left" data-tour="messages-value-view-format">
                  <option value="json">{{ t.messages.json }}</option>
                  <option value="raw">{{ t.messages.raw }}</option>
                  <option value="hex">{{ t.messages.hex }}</option>
                </select>
              </div>
              <button class="btn btn-ghost btn-xs px-1 min-h-[18px] h-[18px]" @click="copyValue" :title="t.messages.copyValue">
                <svg xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="1.5" stroke="currentColor" class="w-3 h-3">
                  <path stroke-linecap="round" stroke-linejoin="round" d="M15.666 3.888A2.25 2.25 0 0 0 13.5 2.25h-3c-1.03 0-1.9.693-2.166 1.638m7.332 0c.055.194.084.4.084.612v0a.75.75 0 0 1-.75.75H9a.75.75 0 0 1-.75-.75v0c0-.212.03-.418.084-.612m7.332 0c.646.049 1.288.11 1.927.184 1.1.128 1.907 1.077 1.907 2.185V19.5a2.25 2.25 0 0 1-2.25 2.25H6.75A2.25 2.25 0 0 1 4.5 19.5V6.257c0-1.108.806-2.057 1.907-2.185a48.208 48.208 0 0 1 1.927-.184" />
                </svg>
              </button>
            </div>
            <div v-if="selectedMessage.vt" class="flex items-center gap-2 mb-1 px-1.5 py-1 rounded bg-warning/10 border border-warning/30 text-warning text-[10px]">
              <span class="flex-1">{{ t.messages.valueTruncated }}</span>
              <button
                class="btn btn-warning btn-xs px-1.5 min-h-[20px] h-[20px]"
                :disabled="fullValueLoading"
                @click="loadFullValue"
              >
                <span v-if="fullValueLoading" class="loading loading-spinner loading-xs"></span>
                {{ fullValueLoading ? t.messages.loading : t.messages.loadFullValue }}
              </button>
            </div>
            <pre
              v-if="valueViewFormat === 'json'"
              ref="valuePreRef"
              class="bg-base-100 p-1.5 rounded text-xs font-mono overflow-auto whitespace-pre-wrap border border-base-content/5 flex-1 json-highlight"
              v-html="highlightJson(formatValue(selectedMessage.v, valueViewFormat))"
            ></pre>
            <pre
              v-else
              ref="valuePreRef"
              class="bg-base-100 p-1.5 rounded text-xs font-mono overflow-auto whitespace-pre-wrap border border-base-content/5 flex-1"
            >{{ formatValue(selectedMessage.v, valueViewFormat) }}</pre>
          </div>
        </div>
      </div>
    </div>

    <!-- Send Message Modal -->
    <SendMessageModal
      ref="sendModalRef"
      v-model="showSendModal"
      :topic-name="selectedTopic || ''"
      :cluster-name="clusterName || ''"
      :partitions="partitions"
      :initial-partition="messageFormPartition"
      :initial-key="messageFormKey"
      :initial-value="messageFormValue"
      @submit="handleSubmit"
    />

    <!-- Delete Topic Dialog -->
    <DeleteTopicDialog
      ref="deleteTopicDialogRef"
      :cluster="selectedCluster || ''"
      :topic="selectedTopic || ''"
      @deleted="handleTopicDeleted"
    />

    <!-- Sent Message History Panel (covers entire interface including toolbar) -->
    <div v-if="showHistory" class="absolute inset-0 overflow-y-auto bg-base-100 z-30">
      <SentMessageHistory :t="t" :cluster="selectedCluster" :topic="selectedTopic" @select="handleSelectHistory" @close="showHistory = false" />
    </div>
  </div>
</template>

<script setup lang="ts">
import { ref, computed, onMounted, onUnmounted, watch, shallowRef, nextTick, reactive } from 'vue';
import { useRoute, useRouter } from 'vue-router';
import { RecycleScroller } from 'vue-virtual-scroller';
import { apiClient } from '@/api/client';
import type {
  StreamHandle,
  MessageSearchProgress,
  MessageSearchCompletion,
  MessageSearchStopReason,
  MessageBrowseCompletion,
} from '@/api/client';
import { useToast } from '@/composables/useToast';
import { useLanguageStore } from '@/stores/language';
import { useCanGoBack } from '@/composables/useCanGoBack';
import { highlightJsonWithTemplate, clearTemplateCache } from '@/utils/json-highlight';
import { formatJson } from '@/utils/json';
import FavoriteButton from '@/components/FavoriteButton.vue';
import SendMessageModal from '@/components/SendMessageModal.vue';
import SentMessageHistory from '@/components/SentMessageHistory.vue';
import DeleteTopicDialog from '@/components/DeleteTopicDialog.vue';
import { save } from '@tauri-apps/plugin-dialog';
import { writeFile } from '@tauri-apps/plugin-fs';

// 键盘导航方向类型
type NavigationDirection = 'up' | 'down';

const route = useRoute();
const router = useRouter();
const { canGoBack, goBack } = useCanGoBack();
const { showSuccess, showError } = useToast();
const languageStore = useLanguageStore();
const t = computed(() => languageStore.t);

// 消息类型 - 使用紧凑格式（短字段名减少内存占用）
interface Message {
  p: number;          // partition
  o: number;          // offset
  k: string | null;   // key
  v: string | null;   // value
  ts: number | null;  // timestamp
  uid: string;        // 唯一 ID，用于虚拟滚动
  vt?: boolean;       // value 被截断（可用 message.get 拉取完整内容）
}

interface BrowseSession {
  signature: string;
  cluster: string;
  topic: string;
  partition: string | number;
  partitions: number[];
  fetchMode: 'newest' | 'oldest';
  maxMessages: number;
  startTime?: number;
  endTime?: number;
  nextCursor?: unknown;
  complete: boolean;
  hasMore: boolean;
  status: 'running' | 'stopped' | 'failed' | 'complete';
  completedPages: number;
  retentionTruncated: boolean;
}

/// 一个关键词搜索会话跨多个流式请求存活，游标和统计只在完整批次结束后推进。
interface SearchSession {
  signature: string;
  fetchMode: 'newest' | 'oldest';
  hasTimeFilter: boolean;
  nextCursor?: unknown;
  complete: boolean;
  hasMore: boolean;
  stopReason: MessageSearchStopReason | null;
  idleBatches: number;
  retentionTruncated: boolean;
  resultBudget: number;
  remainingResults: number;
  scannedMessages: number;
  scannedBytes: number;
  matchedMessages: number;
  partitionsCompleted: number;
  partitionsTotal: number;
  elapsedMs: number;
}

const EMPTY_SEARCH_PROGRESS = (): MessageSearchProgress => ({
  scanned_messages: 0,
  scanned_bytes: 0,
  matched_messages: 0,
  partitions_completed: 0,
  partitions_total: 0,
  elapsed_ms: 0,
});

// Props - 从父组件接收 cluster 和 topic
const props = defineProps<{
  cluster?: string;
  topic?: string;
}>();

const emit = defineEmits<{
  navigate: [{ path: string; query?: Record<string, string> }];
}>();

// 状态 - 使用 shallowRef 避免深度响应式带来的性能问题
const partitions = ref<number[]>([]);
const messages = shallowRef<Message[]>([]);
const selectedMessage = ref<any>(null);
const valueViewFormat = ref<'json' | 'raw' | 'hex'>('json');
// 完整内容加载状态（value 被截断的大消息按需拉取）
const fullValueLoading = ref<boolean>(false);

// 拉取被截断消息的完整内容（后端按 partition+offset 精确 seek，成本极低）
async function loadFullValue() {
  const msg = selectedMessage.value;
  if (!msg || !msg.vt || fullValueLoading.value) return;
  fullValueLoading.value = true;
  try {
    const full = await apiClient.getMessage(selectedCluster.value, selectedTopic.value, msg.p, msg.o);
    // 用户可能已切换到其他消息，仅当仍选中同一条时更新
    if (selectedMessage.value === msg) {
      msg.v = full.value ?? '';
      msg.vt = false;
    }
    // 同步更新列表中的同一条记录
    const item = messages.value.find((m) => m.uid === msg.uid);
    if (item) {
      item.v = full.value ?? '';
      item.vt = false;
    }
  } catch (e: any) {
    console.error('[MessageQueryTool] Failed to load full value:', e);
    error.value = e?.message || String(e);
  } finally {
    fullValueLoading.value = false;
  }
}
const panelHeight = ref(380); // 默认高度增加到 380px
// 用于强制刷新 JSON 高亮的响应式变量
const jsonHighlightRefresh = ref(0);
// 虚拟滚动 ref
const scrollerRef = ref<any>(null);
const scrollerRefMobile = ref<any>(null);
// 详情面板 ref
const keyPreRef = ref<HTMLElement | null>(null);
const valuePreRef = ref<HTMLElement | null>(null);

// 按时间戳排序状态：'asc' | 'desc' | null（null 表示按查询顺序）
const timestampSort = ref<'asc' | 'desc' | null>('desc');
// 按键排序状态：'asc' | 'desc' | null（null 表示不按键排序）
const keySort = ref<'asc' | 'desc' | null>(null);
// 按偏移量排序状态：'asc' | 'desc' | null（null 表示不按偏移量排序）
const offsetSort = ref<'asc' | 'desc' | null>(null);
// 按分区排序状态：'asc' | 'desc' | null（null 表示不按分区排序）
const partitionSort = ref<'asc' | 'desc' | null>(null);

// 排序后的消息数组 - 维护单一引用避免重复创建副本
const sortedMessages = shallowRef<Message[]>([]);

// 重新计算排序结果
function recomputeSortedMessages() {
  const src = messages.value;
  // 如果没有任何排序，直接返回原始数据
  if (!timestampSort.value && !keySort.value && !offsetSort.value && !partitionSort.value) {
    sortedMessages.value = src;
    return;
  }
  // 复用同一数组引用，避免 shallowRef 每次都触发新订阅者
  const result = [...src];
  result.sort((a, b) => {
    // 优先按分区排序（如果启用了）
    if (partitionSort.value) {
      const partA = a.p ?? 0;
      const partB = b.p ?? 0;
      if (partA !== partB) {
        return partitionSort.value === 'asc' ? partA - partB : partB - partA;
      }
    }
    // 其次按偏移量排序（如果启用了）
    if (offsetSort.value) {
      const offsetA = a.o ?? 0;
      const offsetB = b.o ?? 0;
      if (offsetA !== offsetB) {
        return offsetSort.value === 'asc' ? offsetA - offsetB : offsetB - offsetA;
      }
    }
    // 其次按键排序（如果启用了）
    if (keySort.value) {
      const keyA = a.k ?? '';
      const keyB = b.k ?? '';
      // 先按字符长度排序
      if (keyA.length !== keyB.length) {
        return keySort.value === 'asc' ? keyA.length - keyB.length : keyB.length - keyA.length;
      }
      // 长度相同按字典序排序
      const cmp = keyA.localeCompare(keyB);
      if (cmp !== 0) {
        return keySort.value === 'asc' ? cmp : -cmp;
      }
    }
    // 最后按时间戳排序
    const tsA = a.ts ?? 0;
    const tsB = b.ts ?? 0;
    if (tsA !== tsB && timestampSort.value) {
      return timestampSort.value === 'asc' ? tsA - tsB : tsB - tsA;
    }
    return 0;
  });
  sortedMessages.value = result;
}

// 监听 messages 和排序状态变化，按需重算
watch([messages, timestampSort, keySort, offsetSort, partitionSort], recomputeSortedMessages);

// 切换时间戳排序
function toggleTimestampSort() {
  // 切换时间戳排序时，清除其他排序
  keySort.value = null;
  offsetSort.value = null;
  partitionSort.value = null;
  if (timestampSort.value === null) {
    timestampSort.value = 'desc'; // 默认降序（最新的在前）
  } else if (timestampSort.value === 'desc') {
    timestampSort.value = 'asc';
  } else {
    timestampSort.value = null; // 回到原始顺序
  }
}

// 切换键排序
function toggleKeySort() {
  // 切换键排序时，清除偏移量和分区排序
  offsetSort.value = null;
  partitionSort.value = null;
  if (keySort.value === null) {
    keySort.value = 'asc'; // 默认升序（A-Z）
  } else if (keySort.value === 'asc') {
    keySort.value = 'desc';
  } else {
    keySort.value = null; // 回到不按键排序
  }
}

// 切换偏移量排序
function toggleOffsetSort() {
  // 切换偏移量排序时，清除其他排序
  keySort.value = null;
  partitionSort.value = null;
  if (offsetSort.value === null) {
    offsetSort.value = 'asc'; // 默认升序（从小到大）
  } else if (offsetSort.value === 'asc') {
    offsetSort.value = 'desc';
  } else {
    offsetSort.value = null; // 回到不按偏移量排序
  }
}

// 切换分区排序
function togglePartitionSort() {
  // 切换分区排序时，清除其他排序
  keySort.value = null;
  offsetSort.value = null;
  if (partitionSort.value === null) {
    partitionSort.value = 'asc'; // 默认升序（从小到大）
  } else if (partitionSort.value === 'asc') {
    partitionSort.value = 'desc';
  } else {
    partitionSort.value = null; // 回到不按分区排序
  }
}

// 查询参数
const selectedCluster = ref('');
const clusterName = computed(() => selectedCluster.value);
const selectedTopic = ref('');
const selectedPartition = ref<string | number>('all');
const fetchMode = ref<'newest' | 'oldest'>('newest');
const maxMessages = ref(100);
const searchKeyword = ref('');
const searchIn = ref<'all' | 'key' | 'value'>('all');

// 时间范围筛选
const showTimeFilters = ref(false);
const filters = reactive({
  startTime: '',
  endTime: '',
});

// UI 状态
const loading = ref(false);
const error = ref('');
const lastQueryTime = ref(0);

// SSE 流式状态（filtered=true 表示带搜索/时间过滤，总数无法预估，进度按不确定模式展示）
const streamingProgress = ref<{ received: number; total: number; isStreaming: boolean; filtered?: boolean }>({ received: 0, total: 0, isStreaming: false });
let currentAbortController: StreamHandle | null = null;
let currentRequestId = 0;
let isAborted = false;  // 取消标志
// 非响应式消息缓存，减少响应式更新频率
let pendingMessages: Message[] = [];
// 与后端动态推送批次一致：首批 100 条，后续 500 条。
const STREAM_INITIAL_BATCH_HINT = 100;
const STREAM_BATCH_HINT = 500;
// 本次查询是否已收到新数据（第一批新数据到达时才清空旧列表）
let hasNewData = false;
// 加载超时保护定时器
let loadingTimeoutId: ReturnType<typeof setTimeout> | null = null;

// 普通浏览会话：只保存最后完整页的游标；失败/取消页允许重读并依靠 partition+offset 去重。
const browseSession = ref<BrowseSession | null>(null);
const currentBrowseProgress = ref<MessageSearchProgress>(EMPTY_SEARCH_PROGRESS());
const browsePageReceived = ref(0);
let browseRunId = 0;
let cancelActiveBrowsePage: (() => void) | null = null;
let browseMessageIds = new Set<string>();

function currentBrowseSignature(): string {
  return JSON.stringify({
    cluster: selectedCluster.value,
    topic: selectedTopic.value,
    partition: selectedPartition.value,
    fetchMode: fetchMode.value,
    maxMessages: maxMessages.value,
    startTime: filters.startTime,
    endTime: filters.endTime,
  });
}

function resetBrowseSession() {
  browseSession.value = null;
  currentBrowseProgress.value = EMPTY_SEARCH_PROGRESS();
  browsePageReceived.value = 0;
  browseMessageIds = new Set<string>();
}

const browseSessionMatchesInputs = computed(() => {
  return !!browseSession.value && browseSession.value.signature === currentBrowseSignature();
});

const canResumeBrowse = computed(() => {
  return !loading.value
    && !!browseSession.value?.hasMore
    && browseSessionMatchesInputs.value
    && !searchKeyword.value.trim();
});

const browseWaitingPartitions = computed(() => {
  return currentBrowseProgress.value.waiting_partitions || [];
});

const browsePageLabel = computed(() => {
  const session = browseSession.value;
  if (!session) return '';
  const page = session.complete
    ? Math.max(1, session.completedPages)
    : session.completedPages + 1;
  return (t.value.messages.browsePage || 'Page {page}').replace('{page}', String(page));
});

const browseStatusText = computed(() => {
  switch (browseSession.value?.status) {
    case 'running': return t.value.messages.browseAutoLoading;
    case 'failed': return t.value.messages.browseFailed;
    case 'complete': return t.value.messages.browseComplete;
    default: return t.value.messages.browseStopped;
  }
});

// 关键词搜索会话。普通浏览不会创建该会话，因此搜索游标与浏览游标互不影响。
const searchSession = ref<SearchSession | null>(null);
const currentSearchProgress = ref<MessageSearchProgress>(EMPTY_SEARCH_PROGRESS());
const searchScanTarget = ref(0);
let autoContinue = false;
let searchRunId = 0;
let cancelActiveSearchBatch: (() => void) | null = null;
let searchMessageIds = new Set<string>();

function currentSearchSignature(): string {
  return JSON.stringify({
    cluster: selectedCluster.value,
    topic: selectedTopic.value,
    partition: selectedPartition.value,
    fetchMode: fetchMode.value,
    maxMessages: maxMessages.value,
    keyword: searchKeyword.value.trim(),
    searchIn: searchIn.value,
    startTime: filters.startTime,
    endTime: filters.endTime,
  });
}

function resetSearchSession() {
  autoContinue = false;
  searchSession.value = null;
  currentSearchProgress.value = EMPTY_SEARCH_PROGRESS();
  searchScanTarget.value = 0;
  searchMessageIds = new Set<string>();
}

const searchSessionMatchesInputs = computed(() => {
  return !!searchSession.value && searchSession.value.signature === currentSearchSignature();
});

const hasInputTimeFilter = computed(() => !!filters.startTime || !!filters.endTime);
const fullScanUsesTimeRange = computed(() => {
  if (searchSessionMatchesInputs.value && searchSession.value) {
    return searchSession.value.hasTimeFilter;
  }
  return hasInputTimeFilter.value;
});

const continueSearchLabel = computed(() => {
  return searchSession.value?.fetchMode === 'oldest'
    ? t.value.messages.continueSearchNewer
    : t.value.messages.continueSearchOlder;
});

const canContinueSearch = computed(() => {
  return !loading.value
    && !!selectedCluster.value
    && !!selectedTopic.value
    && !!searchKeyword.value.trim()
    && searchSessionMatchesInputs.value
    && !!searchSession.value?.hasMore;
});

const canScanAll = computed(() => {
  if (loading.value || !selectedCluster.value || !selectedTopic.value || !searchKeyword.value.trim()) {
    return false;
  }
  return !searchSessionMatchesInputs.value || !!searchSession.value?.hasMore;
});

const searchStats = computed(() => {
  const session = searchSession.value;
  if (!session) {
    return { found: 0, scannedMessages: 0, scannedBytes: 0, partitionsCompleted: 0, partitionsTotal: 0 };
  }
  const progress = loading.value ? currentSearchProgress.value : EMPTY_SEARCH_PROGRESS();
  return {
    found: loading.value
      ? session.matchedMessages + progress.matched_messages
      : messages.value.length,
    scannedMessages: session.scannedMessages + progress.scanned_messages,
    scannedBytes: session.scannedBytes + progress.scanned_bytes,
    partitionsCompleted: loading.value
      ? Math.max(session.partitionsCompleted, progress.partitions_completed)
      : session.partitionsCompleted,
    partitionsTotal: loading.value
      ? (progress.partitions_total || session.partitionsTotal)
      : session.partitionsTotal,
  };
});

const searchBatchPercent = computed(() => {
  if (!searchScanTarget.value) return 0;
  return Math.min(100, (currentSearchProgress.value.scanned_messages / searchScanTarget.value) * 100);
});

const emptyMessagesText = computed(() => {
  const session = searchSession.value;
  if (!session) return t.value.messages.noMessages;
  return session.complete
    ? t.value.messages.searchNoMatchesComplete
    : t.value.messages.searchNoMatchesPartial;
});

function formatScannedBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 B';
  const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB'];
  const unitIndex = Math.min(Math.floor(Math.log(bytes) / Math.log(1024)), units.length - 1);
  const value = bytes / Math.pow(1024, unitIndex);
  return `${value.toFixed(unitIndex === 0 ? 0 : value >= 100 ? 0 : value >= 10 ? 1 : 2)} ${units[unitIndex]}`;
}

// 重置状态
function resetMessageState() {
  pendingMessages = [];
  hasNewData = false;
  streamingProgress.value = { received: 0, total: 0, isStreaming: false };
}

// 第一批新数据到达时才清空旧列表（在此之前保留旧数据展示，避免查询期间界面空白）
// 首批 100 条立即显示；后续按 500 条/现有消息 25% 摊平合并，减少大结果集的全量排序次数。
function mergePendingMessages(force = true) {
  if (pendingMessages.length === 0) return;
  const mergeThreshold = browseSession.value && loading.value
    ? 1
    : (!hasNewData || messages.value.length === 0
      ? STREAM_INITIAL_BATCH_HINT
      : Math.max(STREAM_BATCH_HINT, messages.value.length * 0.25));
  if (!force && pendingMessages.length < mergeThreshold) {
    return;
  }
  if (!hasNewData) {
    messages.value = [];
    hasNewData = true;
  }
  // 合并到 messages，而不是覆盖
  messages.value = [...messages.value, ...pendingMessages];
  pendingMessages = [];
}

// 批量更新 UI，动态调整更新频率
// 虚拟滚动只会渲染可见区域，所以更新频率可以更高
let updateTimer: ReturnType<typeof setTimeout> | null = null;
function scheduleUpdate() {
  if (updateTimer) return;

  // 动态计算更新间隔：消息越多，间隔越长，避免 UI 卡顿
  // 基础间隔 50ms，每 100 条消息增加 25ms，最大 300ms
  const pendingCount = pendingMessages.length;
  const updateInterval = Math.min(300, Math.max(50, 50 + Math.floor(pendingCount / 100) * 25));

  updateTimer = setTimeout(() => {
    updateTimer = null;
    const count = pendingMessages.length;
    if (count > 0) {
      const before = messages.value.length;
      mergePendingMessages(false);
      // 未达批量合并阈值时，不需要刷新虚拟滚动
      if (messages.value.length === before && hasNewData) return;
      // 强制刷新虚拟滚动
      nextTick(() => {
        scrollerRef.value?.refresh();
        scrollerRefMobile.value?.refresh();
      });
    }
  }, updateInterval);
}

// 发送消息弹框状态
const sendModalRef = ref<InstanceType<typeof SendMessageModal> | null>(null);
const showSendModal = ref(false);
const messageFormPartition = ref(0);
const messageFormKey = ref('');
const messageFormValue = ref('');

// 发送历史状态
const showHistory = ref(false);

// Column widths for the message table (in px)
type ColumnKey = 'partition' | 'offset' | 'timestamp' | 'key' | 'value' | 'actions';
// 英文表头（大写 + 字距）比中文宽很多，需要更大的默认列宽避免重叠
const DEFAULT_COLUMN_WIDTHS: Record<'zh' | 'en', Record<ColumnKey, number>> = {
  zh: { partition: 48, offset: 64, timestamp: 112, key: 80, value: 200, actions: 40 },
  en: { partition: 70, offset: 62, timestamp: 104, key: 60, value: 200, actions: 50 },
};
const columnWidths = ref<Record<ColumnKey, number>>({ ...DEFAULT_COLUMN_WIDTHS[languageStore.currentLanguage] });
// 切换语言时重置为该语言的默认列宽
watch(() => languageStore.currentLanguage, (lang) => {
  columnWidths.value = { ...DEFAULT_COLUMN_WIDTHS[lang] };
});
const columnResizing = ref(false);
const resizeColumn = ref<ColumnKey | null>(null);
const resizeStartX = ref(0);
const resizeStartWidth = ref(0);

// Detail panel search
const detailSearchActive = ref(false);
const detailSearchQuery = ref('');
const detailSearchInputRef = ref<HTMLInputElement | null>(null);
const detailContentRef = ref<HTMLElement | null>(null);
const detailMatchIndex = ref(0);
const detailMatchCount = ref(0);

function startColumnResize(col: ColumnKey, e: MouseEvent) {
  e.preventDefault();
  e.stopPropagation();
  columnResizing.value = true;
  resizeColumn.value = col;
  resizeStartX.value = e.clientX;
  resizeStartWidth.value = columnWidths.value[col];
  document.addEventListener('mousemove', onColumnResize);
  document.addEventListener('mouseup', stopColumnResize);
  document.body.style.cursor = 'col-resize';
  document.body.style.userSelect = 'none';
}

function onColumnResize(e: MouseEvent) {
  if (!resizeColumn.value) return;
  const delta = e.clientX - resizeStartX.value;
  const newWidth = Math.max(30, resizeStartWidth.value + delta);
  columnWidths.value[resizeColumn.value] = newWidth;
}

function stopColumnResize() {
  columnResizing.value = false;
  resizeColumn.value = null;
  document.removeEventListener('mousemove', onColumnResize);
  document.removeEventListener('mouseup', stopColumnResize);
  document.body.style.cursor = '';
  document.body.style.userSelect = '';
}

function toggleHistory() {
  showHistory.value = !showHistory.value;
}

// 查看 Topic 的消费者组
function viewTopicConsumerGroups() {
  if (!selectedCluster.value || !selectedTopic.value) return;
  // 跳转到 topic-consumer-groups 页面
  emit('navigate', {
    path: '/topic-consumer-groups',
    query: {
      cluster: selectedCluster.value,
      topic: selectedTopic.value,
    },
  });
}

// 删除当前 Topic
const deleteTopicDialogRef = ref<InstanceType<typeof DeleteTopicDialog> | null>(null);

function handleDeleteTopic() {
  if (!selectedCluster.value || !selectedTopic.value) return;
  deleteTopicDialogRef.value?.open();
}

function handleTopicDeleted(cluster: string, topic: string) {
  window.dispatchEvent(new CustomEvent('topic-deleted', { detail: { cluster, topic } }));
  // 如果删除的是当前正在查看的 topic，清空右侧界面
  if (cluster === selectedCluster.value && topic === selectedTopic.value) {
    stopQuery();
    resetSearchSession();
    resetBrowseSession();
    selectedTopic.value = '';
    messages.value = [];
    selectedMessage.value = null;
  }
}

// 处理选择历史消息
function handleSelectHistory(message: { cluster_id: string; topic_name: string; partition: number; message_key: string | null; message_value: string; headers?: any }) {
  // 填充表单
  messageFormPartition.value = message.partition;
  messageFormKey.value = message.message_key || '';
  messageFormValue.value = message.message_value;
  // 关闭历史面板
  showHistory.value = false;
  // 打开弹窗
  showSendModal.value = true;
}

// 计算属性
const canQuery = computed(() => {
  return !!selectedCluster.value && !!selectedTopic.value && !loading.value;
});

// 方法
async function loadPartitions() {
  if (!selectedCluster.value || !selectedTopic.value) return;

  const cluster = selectedCluster.value;
  const topic = selectedTopic.value;
  try {
    const detail = await apiClient.getTopicDetail(cluster, topic);
    // 异步返回时页面可能已切换，旧响应不能覆盖新 Topic 的分区。
    if (selectedCluster.value !== cluster || selectedTopic.value !== topic) return;
    partitions.value = detail.partitions?.map((p: { id: number }) => p.id) || [];
  } catch (e) {
    console.error('Failed to fetch partitions:', e);
  }
}

// 记录浏览历史
async function recordHistory() {
  if (!selectedCluster.value || !selectedTopic.value) return;
  try {
    await apiClient.recordTopicHistory(selectedCluster.value, selectedTopic.value);
  } catch (e) {
    console.error('[MessageQueryTool] Failed to record history:', e);
  }
}

async function startNewSearch(scanAll: boolean) {
  if (loading.value || !selectedCluster.value || !selectedTopic.value || !searchKeyword.value.trim()) return;
  if (!validateQueryTimeFilters()) return;

  stopQuery();
  resetSearchSession();
  resetBrowseSession();
  resetMessageState();
  messages.value = [];
  selectedMessage.value = null;
  error.value = '';
  isAborted = false;

  const partitionCount = selectedPartition.value === 'all'
    ? Math.max(1, partitions.value.length)
    : 1;
  const batchSize = Math.max(1, Number(maxMessages.value) || 100);
  const resultBudget = Math.min(5000, batchSize * partitionCount);
  const session: SearchSession = {
    signature: currentSearchSignature(),
    fetchMode: fetchMode.value,
    hasTimeFilter: hasInputTimeFilter.value,
    complete: false,
    hasMore: true,
    stopReason: null,
    idleBatches: 0,
    retentionTruncated: false,
    resultBudget,
    remainingResults: resultBudget,
    scannedMessages: 0,
    scannedBytes: 0,
    matchedMessages: 0,
    partitionsCompleted: 0,
    partitionsTotal: partitionCount,
    elapsedMs: 0,
  };
  searchSession.value = session;
  await executeSearch(searchSession.value!, scanAll);
}

function buildSearchParams(session: SearchSession): any {
  const params: Record<string, unknown> = {
    max_messages: Math.max(1, Number(maxMessages.value) || 100),
    fetchMode: session.fetchMode,
    sort: session.fetchMode === 'newest' ? 'desc' : 'asc',
    search: searchKeyword.value.trim(),
    search_in: searchIn.value,
    // 首批严格保持“每分区最新 N 条”的快速搜索；续扫扩大窗口以减少请求数。
    scan_batch_size: session.nextCursor === undefined
      ? Math.max(1, Number(maxMessages.value) || 100)
      : Math.max(1000, Number(maxMessages.value) || 100),
    max_scan_bytes: 64 * 1024 * 1024,
    // 连续空批次通常意味着 Broker 响应较慢；逐步延长本批时间，避免反复重建 consumer。
    max_scan_duration_ms: session.idleBatches >= 2 ? 30000 : 10000,
    // max_results 是整个会话的剩余预算，而不是每批重新发放的额度。
    max_results: session.remainingResults,
  };
  if (session.nextCursor !== undefined) {
    params.search_cursor = session.nextCursor;
  }
  if (selectedPartition.value !== 'all') {
    params.partition = selectedPartition.value;
  } else if (partitions.value.length > 0) {
    params.partitions = partitions.value;
  }
  if (filters.startTime) {
    const startDate = parseDateTime(filters.startTime);
    if (startDate) params.start_time = startDate.getTime();
  }
  if (filters.endTime) {
    const endDate = parseDateTime(filters.endTime);
    if (endDate) params.end_time = endDate.getTime();
  }
  return params;
}

function runSearchBatch(
  session: SearchSession,
  runStartedAt: number,
): Promise<MessageSearchCompletion | null> {
  return new Promise((resolve) => {
    currentRequestId++;
    const requestId = currentRequestId;
    let settled = false;
    // 游标只在上批 complete 后推进，因此取消/失败时必须回滚本批已展示结果，
    // 否则续扫重试会造成统计和结果预算重复扣减（界面去重并不能修正预算）。
    const batchInitialMessageCount = messages.value.length;
    const batchInitialMessageIds = new Set(searchMessageIds);

    const clearBatchTimeout = () => {
      if (loadingTimeoutId) {
        clearTimeout(loadingTimeoutId);
        loadingTimeoutId = null;
      }
    };
    const finish = (result: MessageSearchCompletion | null) => {
      if (settled) return;
      settled = true;
      clearBatchTimeout();
      if (result === null) {
        pendingMessages = [];
        messages.value = messages.value.slice(0, batchInitialMessageCount);
        searchMessageIds = batchInitialMessageIds;
        if (selectedMessage.value && !searchMessageIds.has(selectedMessage.value.uid)) {
          selectedMessage.value = null;
        }
      }
      if (cancelActiveSearchBatch === cancel) {
        cancelActiveSearchBatch = null;
      }
      resolve(result);
    };
    const cancel = () => finish(null);
    cancelActiveSearchBatch = cancel;

    // 搜索总是追加；新搜索已在 startNewSearch 中明确清空旧结果。
    pendingMessages = [];
    hasNewData = true;
    currentSearchProgress.value = EMPTY_SEARCH_PROGRESS();
    searchScanTarget.value = 0;
    streamingProgress.value = { received: 0, total: 0, isStreaming: false, filtered: true };

    // 每个批次独立设置保护超时；自动全量扫描没有整个会话的 90 秒上限。
    loadingTimeoutId = setTimeout(() => {
      if (requestId !== currentRequestId || settled) return;
      if (searchSession.value === session) {
        session.stopReason = 'timeout';
        error.value = t.value.messages.queryTimeout;
      }
      stopQuery();
      finish(null);
    }, 90000);

    try {
      currentAbortController = apiClient.getMessagesStream(
        selectedCluster.value,
        selectedTopic.value,
        buildSearchParams(session),
        {
          onStart: (data) => {
            if (requestId !== currentRequestId || isAborted || settled) return;
            searchScanTarget.value = data.scan_target || 0;
            streamingProgress.value = {
              received: 0,
              total: data.total_target,
              isStreaming: true,
              filtered: true,
            };
            if (data.partitions > 0) {
              currentSearchProgress.value.partitions_total = data.partitions;
            }
          },
          onBatch: (newMessages, progress, total) => {
            if (requestId !== currentRequestId || isAborted || settled) return;
            streamingProgress.value.received = progress;
            streamingProgress.value.total = total;
            lastQueryTime.value = Math.round(performance.now() - runStartedAt);
            for (const msg of newMessages) {
              const uid = `${msg.partition}-${msg.offset}`;
              // 游标续扫或取消重试可能重叠，按 partition-offset 全局去重。
              if (searchMessageIds.has(uid)) continue;
              searchMessageIds.add(uid);
              pendingMessages.push({
                p: msg.partition,
                o: msg.offset,
                k: msg.key || '',
                v: msg.value || '',
                ts: msg.timestamp || null,
                uid,
                vt: msg.value_truncated || undefined,
              });
            }
            scheduleUpdate();
          },
          onProgress: (progress) => {
            if (requestId !== currentRequestId || isAborted || settled) return;
            // 仅更新当前批；展示时再加上已完成批次的累计值。
            currentSearchProgress.value = { ...progress };
            lastQueryTime.value = Math.round(performance.now() - runStartedAt);
          },
          onComplete: (data) => {
            if (requestId !== currentRequestId || isAborted || settled) {
              finish(null);
              return;
            }
            if (updateTimer) {
              clearTimeout(updateTimer);
              updateTimer = null;
            }
            mergePendingMessages(true);
            streamingProgress.value.isStreaming = false;
            currentAbortController = null;
            lastQueryTime.value = Math.round(performance.now() - runStartedAt);

            const summary = data.search;
            if (!summary || searchSession.value !== session) {
              finish(null);
              return;
            }

            // complete 中的扫描值也是本批次值，只在这里结算一次。
            session.scannedMessages += summary.scanned_messages;
            session.scannedBytes += summary.scanned_bytes;
            session.matchedMessages += summary.matched_messages;
            session.partitionsCompleted = summary.partitions_completed;
            session.partitionsTotal = summary.partitions_total;
            session.elapsedMs += summary.elapsed_ms;
            session.remainingResults = Math.max(0, session.remainingResults - summary.matched_messages);
            session.nextCursor = summary.next_cursor;
            session.complete = summary.complete;
            session.hasMore = summary.has_more;
            session.stopReason = summary.stop_reason;
            session.retentionTruncated ||= summary.retention_truncated;
            currentSearchProgress.value = EMPTY_SEARCH_PROGRESS();
            searchScanTarget.value = 0;
            finish(summary);
          },
          onError: (err) => {
            if (requestId !== currentRequestId || isAborted || settled) {
              finish(null);
              return;
            }
            error.value = err;
            if (updateTimer) {
              clearTimeout(updateTimer);
              updateTimer = null;
            }
            mergePendingMessages(true);
            streamingProgress.value.isStreaming = false;
            currentAbortController = null;
            currentSearchProgress.value = EMPTY_SEARCH_PROGRESS();
            searchScanTarget.value = 0;
            finish(null);
          },
        },
      );
    } catch (e: any) {
      if (!isAborted) {
        error.value = e?.message || t.value.messages.queryFailed;
        streamingProgress.value.isStreaming = false;
      }
      finish(null);
    }
  });
}

async function executeSearch(session: SearchSession, scanAll: boolean) {
  const runId = ++searchRunId;
  const runStartedAt = performance.now();
  autoContinue = scanAll;
  loading.value = true;
  error.value = '';
  isAborted = false;

  try {
    // 手动模式至少推进一个有效批次；全量模式跨越所有普通扫描预算。
    while (searchSession.value === session && session.hasMore && runId === searchRunId
      && searchSessionMatchesInputs.value) {
      if (session.remainingResults <= 0) {
        session.stopReason = 'result_limit';
        autoContinue = false;
        break;
      }
      const summary = await runSearchBatch(session, runStartedAt);
      if (!summary || runId !== searchRunId || isAborted) break;
      if (summary.complete || !summary.has_more) {
        autoContinue = false;
        break;
      }
      if (summary.stop_reason === 'result_limit' || summary.stop_reason === 'timeout') {
        autoContinue = false;
        break;
      }
      // time_budget 只是批次边界，不是错误。手动继续也必须跳过连续空批次，
      // 否则每次点击都重新使用 10s 预算并停在同一窗口，累计扫描数永远不增长。
      const idleBatch = !summary.made_progress
        && (summary.stop_reason === 'time_budget' || summary.stop_reason === 'batch_complete');
      if (idleBatch) {
        session.idleBatches += 1;
        const backoffMs = Math.min(3000, session.idleBatches * 500);
        await new Promise<void>((resolve) => setTimeout(resolve, backoffMs));
        if (runId !== searchRunId || isAborted) break;
      } else {
        session.idleBatches = 0;
      }
      // 手动模式在得到有效推进后结束；空批次与全量模式一样自动退避续扫。
      if (!autoContinue && !idleBatch) break;
      if (!['batch_complete', 'message_budget', 'byte_budget', 'time_budget'].includes(summary.stop_reason)) {
        autoContinue = false;
        break;
      }
    }
  } finally {
    if (runId === searchRunId) {
      autoContinue = false;
      loading.value = false;
      streamingProgress.value.isStreaming = false;
      currentAbortController = null;
      currentSearchProgress.value = EMPTY_SEARCH_PROGRESS();
      searchScanTarget.value = 0;
      if (loadingTimeoutId) {
        clearTimeout(loadingTimeoutId);
        loadingTimeoutId = null;
      }
    }
  }
}

async function continueSearchManually() {
  if (loading.value || !searchSession.value) return;
  if (!searchSessionMatchesInputs.value) {
    await startNewSearch(false);
    return;
  }
  const session = searchSession.value;
  if (!session.hasMore) return;
  if (session.stopReason === 'result_limit' || session.remainingResults <= 0) {
    session.remainingResults += session.resultBudget;
  }
  await executeSearch(session, false);
}

async function scanAllMessages() {
  if (!canScanAll.value) return;
  const confirmation = fullScanUsesTimeRange.value
    ? t.value.messages.scanSelectedRangeConfirm
    : t.value.messages.scanAllConfirm;
  if (!window.confirm(confirmation)) return;

  if (searchSessionMatchesInputs.value && searchSession.value?.hasMore) {
    const session = searchSession.value;
    // 点击全量扫描本身是一次手动补充预算；后续再次触及上限仍必须暂停。
    if (session.stopReason === 'result_limit' || session.remainingResults <= 0) {
      session.remainingResults += session.resultBudget;
    }
    await executeSearch(session, true);
  } else {
    await startNewSearch(true);
  }
}

function validateQueryTimeFilters(): boolean {
  if (filters.startTime && !parseDateTime(filters.startTime)) {
    showError(`${t.value.messages.startTime} ${t.value.toast.invalidFormat}`);
    return false;
  }
  if (filters.endTime && !parseDateTime(filters.endTime)) {
    showError(`${t.value.messages.endTime} ${t.value.toast.invalidFormat}`);
    return false;
  }
  if (filters.startTime && filters.endTime) {
    const startDate = parseDateTime(filters.startTime);
    const endDate = parseDateTime(filters.endTime);
    if (startDate && endDate && startDate > endDate) {
      showError(`${t.value.messages.startTime} ${t.value.common.cannotBeGreaterThan} ${t.value.messages.endTime}`);
      return false;
    }
  }
  return true;
}

async function closeSearch() {
  // 输入框 X 和面板右侧关闭按钮共用同一路径；即使关键词已被剪切，
  // 仍能停止自动续扫、销毁搜索会话并恢复普通消息浏览。
  if (loading.value) {
    stopQuery();
  }
  searchKeyword.value = '';
  resetSearchSession();
  error.value = '';
  await queryMessages();
}

async function startNewBrowse() {
  if (loading.value || !selectedCluster.value || !selectedTopic.value) return;
  if (!validateQueryTimeFilters()) return;

  stopQuery();
  resetSearchSession();
  resetBrowseSession();
  resetMessageState();
  messages.value = [];
  selectedMessage.value = null;
  error.value = '';
  isAborted = false;

  const startTime = filters.startTime ? parseDateTime(filters.startTime)?.getTime() : undefined;
  const endTime = filters.endTime ? parseDateTime(filters.endTime)?.getTime() : undefined;
  const session: BrowseSession = {
    signature: currentBrowseSignature(),
    cluster: selectedCluster.value,
    topic: selectedTopic.value,
    partition: selectedPartition.value,
    partitions: [...partitions.value],
    fetchMode: fetchMode.value,
    maxMessages: Math.max(1, Math.floor(Number(maxMessages.value) || 100)),
    startTime,
    endTime,
    complete: false,
    hasMore: true,
    status: 'running',
    completedPages: 0,
    retentionTruncated: false,
  };
  browseSession.value = session;
  // ref 读取返回 Reactive Proxy；必须传入实际存储的对象，分页循环的会话身份判断才成立。
  await executeBrowse(browseSession.value!);
}

function buildBrowseParams(session: BrowseSession): Record<string, unknown> {
  const params: Record<string, unknown> = {
    browse_paged: true,
    max_messages: session.maxMessages,
    fetchMode: session.fetchMode,
    sort: session.fetchMode === 'newest' ? 'desc' : 'asc',
  };
  if (session.nextCursor !== undefined) {
    params.browse_cursor = session.nextCursor;
  }
  if (session.partition !== 'all') {
    params.partition = Number(session.partition);
  } else if (session.partitions.length > 0) {
    params.partitions = [...session.partitions];
  }
  if (session.startTime !== undefined) params.start_time = session.startTime;
  if (session.endTime !== undefined) params.end_time = session.endTime;
  return params;
}

function runBrowsePage(
  session: BrowseSession,
  runStartedAt: number,
): Promise<MessageBrowseCompletion | null> {
  return new Promise((resolve) => {
    currentRequestId++;
    const requestId = currentRequestId;
    let settled = false;

    const clearPageTimeout = () => {
      if (loadingTimeoutId) {
        clearTimeout(loadingTimeoutId);
        loadingTimeoutId = null;
      }
    };
    const finish = (result: MessageBrowseCompletion | null) => {
      if (settled) return;
      settled = true;
      clearPageTimeout();
      if (cancelActiveBrowsePage === cancel) {
        cancelActiveBrowsePage = null;
      }
      resolve(result);
    };
    const cancel = () => finish(null);
    cancelActiveBrowsePage = cancel;

    // 当前页跨失败尝试保留已展示消息和页内去重计数；成功后才由 executeBrowse 清零。
    pendingMessages = [];
    hasNewData = true;
    currentBrowseProgress.value = EMPTY_SEARCH_PROGRESS();
    streamingProgress.value = {
      received: browsePageReceived.value,
      total: 0,
      isStreaming: false,
      filtered: false,
    };

    // 每次尝试独立 90 秒；只取消当前页，不终止整个多页会话。
    loadingTimeoutId = setTimeout(() => {
      if (requestId !== currentRequestId || settled) return;
      error.value = t.value.messages.queryTimeout;
      if (updateTimer) {
        clearTimeout(updateTimer);
        updateTimer = null;
      }
      // 先渲染尾批，再 abort；否则 ID 已去重但 pending 被下次尝试清空会永久缺消息。
      mergePendingMessages(true);
      const handle = currentAbortController;
      currentAbortController = null;
      handle?.abort();
      streamingProgress.value.isStreaming = false;
      finish(null);
    }, 90000);

    try {
      currentAbortController = apiClient.getMessagesStream(
        session.cluster,
        session.topic,
        buildBrowseParams(session),
        {
          onStart: (data) => {
            if (requestId !== currentRequestId || isAborted || settled || browseSession.value !== session) return;
            streamingProgress.value = {
              received: browsePageReceived.value,
              total: data.total_target,
              isStreaming: true,
              filtered: false,
            };
            currentBrowseProgress.value.partitions_total = data.partitions;
            currentBrowseProgress.value.waiting_partitions = session.partition === 'all'
              ? [...session.partitions]
              : [Number(session.partition)];
          },
          onBatch: (newMessages, _progress, total) => {
            if (requestId !== currentRequestId || isAborted || settled || browseSession.value !== session) return;
            streamingProgress.value.total = total;
            streamingProgress.value.isStreaming = true;
            lastQueryTime.value = Math.round(performance.now() - runStartedAt);
            for (const msg of newMessages) {
              const uid = `${msg.partition}-${msg.offset}`;
              // 网络重试从最后完成页游标重读；跨页和跨尝试都按 partition+offset 去重。
              if (browseMessageIds.has(uid)) continue;
              browseMessageIds.add(uid);
              browsePageReceived.value += 1;
              pendingMessages.push({
                p: msg.partition,
                o: msg.offset,
                k: msg.key || '',
                v: msg.value || '',
                ts: msg.timestamp || null,
                uid,
                vt: msg.value_truncated || undefined,
              });
            }
            streamingProgress.value.received = browsePageReceived.value;
            scheduleUpdate();
          },
          onProgress: (progress) => {
            if (requestId !== currentRequestId || isAborted || settled || browseSession.value !== session) return;
            currentBrowseProgress.value = { ...progress };
            lastQueryTime.value = Math.round(performance.now() - runStartedAt);
          },
          onBrowsePageStart: (cursor) => {
            if (requestId !== currentRequestId || isAborted || settled || browseSession.value !== session) return;
            // Fetch 前即固定本页边界；首屏未完成就取消/失败时也从同一 high 重试。
            session.nextCursor = cursor;
          },
          onComplete: (data) => {
            if (requestId !== currentRequestId || isAborted || settled || browseSession.value !== session) {
              finish(null);
              return;
            }
            if (updateTimer) {
              clearTimeout(updateTimer);
              updateTimer = null;
            }
            mergePendingMessages(true);
            streamingProgress.value.isStreaming = false;
            currentAbortController = null;
            lastQueryTime.value = Math.round(performance.now() - runStartedAt);

            const summary = data.browse;
            if (summary) {
              session.retentionTruncated ||= summary.retention_truncated;
            }
            const validSummary = summary
              && summary.page_complete
              && ['complete', 'page_complete'].includes(summary.stop_reason)
              && (!summary.has_more || summary.next_cursor !== undefined)
              && (summary.made_progress || !summary.has_more);
            if (!validSummary) {
              error.value = summary?.stop_reason === 'timeout'
                ? t.value.messages.queryTimeout
                : t.value.messages.queryFailed;
              finish(null);
              return;
            }

            // 只有完整页才提交游标；timeout/cancelled 的候选位置绝不覆盖最后完成页。
            session.nextCursor = summary.next_cursor;
            session.complete = summary.complete;
            session.hasMore = summary.has_more;
            finish(summary);
          },
          onError: (err) => {
            if (requestId !== currentRequestId || isAborted || settled || browseSession.value !== session) {
              finish(null);
              return;
            }
            error.value = err;
            if (updateTimer) {
              clearTimeout(updateTimer);
              updateTimer = null;
            }
            mergePendingMessages(true);
            streamingProgress.value.isStreaming = false;
            currentAbortController = null;
            finish(null);
          },
        },
      );
    } catch (e: any) {
      if (!isAborted) {
        error.value = e?.message || t.value.messages.queryFailed;
        streamingProgress.value.isStreaming = false;
      }
      finish(null);
    }
  });
}

async function executeBrowse(session: BrowseSession) {
  const runId = ++browseRunId;
  const runStartedAt = performance.now();
  session.status = 'running';
  loading.value = true;
  error.value = '';
  isAborted = false;

  try {
    // 同一时刻只有一个后台分页任务；每页成功后才推进到下一页。
    while (browseSession.value === session && session.hasMore && runId === browseRunId
      && browseSessionMatchesInputs.value) {
      const summary = await runBrowsePage(session, runStartedAt);
      if (!summary || runId !== browseRunId || isAborted) {
        if (runId === browseRunId && !isAborted && browseSession.value === session) {
          session.status = 'failed';
        }
        break;
      }

      session.completedPages += 1;
      browsePageReceived.value = 0;
      currentBrowseProgress.value = EMPTY_SEARCH_PROGRESS();
      streamingProgress.value.received = 0;
      if (summary.complete || !summary.has_more) {
        session.complete = true;
        session.hasMore = false;
        session.status = 'complete';
        break;
      }
      // 首屏先完成一次 Vue 渲染，再启动 500 条/分区的后台页。
      await nextTick();
    }
    if (runId === browseRunId && session.status === 'running' && browseSession.value === session) {
      session.status = session.complete ? 'complete' : 'stopped';
    }
  } finally {
    if (runId === browseRunId) {
      loading.value = false;
      streamingProgress.value.isStreaming = false;
      currentAbortController = null;
      currentBrowseProgress.value = EMPTY_SEARCH_PROGRESS();
      if (loadingTimeoutId) {
        clearTimeout(loadingTimeoutId);
        loadingTimeoutId = null;
      }
    }
  }
}

async function resumeBrowse() {
  if (!canResumeBrowse.value || !browseSession.value) return;
  error.value = '';
  await executeBrowse(browseSession.value);
}

async function queryMessages() {
  console.log('[MessageQueryTool] queryMessages called, canQuery:', canQuery.value, 'isAborted:', isAborted);
  if (!canQuery.value) return;
  if (searchKeyword.value.trim()) {
    await startNewSearch(false);
  } else {
    await startNewBrowse();
  }
}

function stopQuery() {
  console.log('[MessageQueryTool] stopQuery called, isAborted:', isAborted, 'currentAbortController:', currentAbortController);
  // 停止必须同时中断自动续扫/分页，但保留会话、最后完成游标和已经展示的结果。
  autoContinue = false;
  searchRunId++;
  browseRunId++;
  const preserveSearchResults = !!searchSession.value;
  const preserveBrowseResults = !!browseSession.value;
  if (browseSession.value?.status === 'running') {
    browseSession.value.status = 'stopped';
  }
  // 取消 SSE 请求
  if (currentAbortController) {
    currentAbortController.abort();
    currentAbortController = null;
  }
  // 增加请求序列号，使之后的回调失效
  currentRequestId++;
  loading.value = false;
  streamingProgress.value.isStreaming = false;
  console.log('[MessageQueryTool] stopQuery set isStreaming = false, currentRequestId:', currentRequestId);
  // 清除加载超时定时器
  if (loadingTimeoutId) {
    clearTimeout(loadingTimeoutId);
    loadingTimeoutId = null;
  }
  // 清除定时器
  if (updateTimer) {
    clearTimeout(updateTimer);
    updateTimer = null;
  }
  if (preserveSearchResults || preserveBrowseResults) {
    // 搜索取消钩子会回滚未完成批；浏览保留当前页已展示数据，重试时全局去重。
    mergePendingMessages(true);
  } else {
    pendingMessages = [];
  }
  currentSearchProgress.value = EMPTY_SEARCH_PROGRESS();
  currentBrowseProgress.value = EMPTY_SEARCH_PROGRESS();
  searchScanTarget.value = 0;
  // 解锁等待 complete 的 Promise；abort 后后端不会再发送终态事件。
  cancelActiveSearchBatch?.();
  cancelActiveSearchBatch = null;
  cancelActiveBrowsePage?.();
  cancelActiveBrowsePage = null;
  // 重置流式进度
  streamingProgress.value = { received: 0, total: 0, isStreaming: false };
  // 设置取消标志（放在最后，阻止后续回调）
  isAborted = true;
}

function exportMessages() {
  if (messages.value.length === 0) return;

  // 将缩写字段名映射为完整字段名
  const exportData = messages.value.map(m => ({
    partition: m.p,
    offset: m.o,
    key: m.k,
    value: m.v,
    timestamp: m.ts,
    uid: m.uid,
  }));

  const data = JSON.stringify(exportData, null, 2);
  const filename = `${selectedTopic.value}_messages_${Date.now()}.json`;

  // 使用原生文件保存对话框
  save({
    defaultPath: filename,
    filters: [{
      name: 'JSON Files',
      extensions: ['json']
    }]
  }).then(async (filePath) => {
    if (filePath) {
      const encoder = new TextEncoder();
      const bytes = encoder.encode(data);
      await writeFile(filePath, bytes);
      showSuccess(t.value.messages.exportSuccess);
    }
  }).catch((err) => {
    console.error('Failed to save file:', err);
    showError(t.value.messages.exportFailed);
  });
}

// 发送消息弹框控制
function openSendModal() {
  // 如果有选中的消息，自动填充 partition、key、value
  if (selectedMessage.value) {
    messageFormPartition.value = selectedMessage.value.p ?? 0;
    messageFormKey.value = selectedMessage.value.k ?? '';
    messageFormValue.value = selectedMessage.value.v ?? '';
  } else {
    // 如果没有选中分区，默认选第一个
    if (partitions.value.length > 0 && messageFormPartition.value === 0) {
      messageFormPartition.value = partitions.value[0] ?? 0;
    }
  }
  showSendModal.value = true;
}

// 处理发送消息提交
async function handleSubmit(data: { partition: number; key: string | undefined; value: string; headers: { key: string; value: string }[] }, keepOpen: boolean) {
  if (!selectedCluster.value || !selectedTopic.value) return;

  // 转换 headers 从数组到对象
  const headersObj: Record<string, string> = {};
  data.headers.forEach(h => {
    if (h.key && h.value) {
      headersObj[h.key] = h.value;
    }
  });

  try {
    const result = await apiClient.sendMessage(selectedCluster.value, selectedTopic.value, {
      partition: data.partition,
      key: data.key,
      value: data.value,
      headers: Object.keys(headersObj).length > 0 ? headersObj : undefined,
    });

    // 设置 offset 到弹窗
    sendModalRef.value?.setLastOffset(result.offset);

    showSuccess(`${t.value.messages.messageSent}! Offset: ${result.offset}`);

    // 发送成功后自动查询消息
    await queryMessages();

    // 只在不需要保持打开时关闭弹框
    if (!keepOpen) {
      showSendModal.value = false;
    }
  } catch (e) {
    console.error('Failed to send message:', e);
    showError(t.value.toast.operationFailed || 'Failed to send message');
  }
}

function formatTime(ts: number | null): string {
  if (!ts) return '-';
  const date = new Date(ts);
  return date.toLocaleString('zh-CN', {
    year: 'numeric',
    month: '2-digit',
    day: '2-digit',
    hour: '2-digit',
    minute: '2-digit',
    second: '2-digit',
  });
}

function truncate(str: string | null, len: number): string {
  if (!str) return '';
  return str.length > len ? str.slice(0, len) + '...' : str;
}

// 辅助函数：获取消息属性
function getMsgPartition(item: any): number { return item?.p ?? 0; }
function getMsgOffset(item: any): number { return item?.o ?? 0; }
function getMsgKey(item: any): string | null { return item?.k; }
function getMsgValue(item: any): string | null { return item?.v; }
function getMsgTimestamp(item: any): number | null { return item?.ts; }

// 键盘导航：处理方向键
function handleKeyNavigation(e: KeyboardEvent) {
  // 只在有消息列表且详情面板未打开时响应
  if (sortedMessages.value.length === 0) return;

  // 如果详情面板打开且焦点在面板内，不处理方向键（让用户可以编辑/选择文本）
  const activeElement = document.activeElement;
  const isDetailPanelFocused = selectedMessage.value && (
    keyPreRef.value?.contains(activeElement) ||
    valuePreRef.value?.contains(activeElement)
  );
  if (isDetailPanelFocused) return;

  if (e.key === 'ArrowDown') {
    e.preventDefault();
    navigateMessage('down');
  } else if (e.key === 'ArrowUp') {
    e.preventDefault();
    navigateMessage('up');
  }
}

// 导航到上一条或下一条消息
function navigateMessage(direction: NavigationDirection) {
  const currentIndex = selectedMessage.value
    ? sortedMessages.value.findIndex((msg) => {
        return msg.p === selectedMessage.value?.p && msg.o === selectedMessage.value?.o;
      })
    : -1;

  let newIndex: number;
  if (direction === 'down') {
    newIndex = currentIndex < sortedMessages.value.length - 1 ? currentIndex + 1 : 0; // 循环到第一条
  } else {
    newIndex = currentIndex > 0 ? currentIndex - 1 : sortedMessages.value.length - 1; // 循环到最后一条
  }

  const targetMessage = sortedMessages.value[newIndex];
  if (targetMessage) {
    selectedMessage.value = targetMessage;
    scrollToSelectedMessage();
  }
}

// 滚动虚拟列表使选中消息可见
function scrollToSelectedMessage() {
  if (!selectedMessage.value) return;

  const scroller = scrollerRef.value;
  if (!scroller) return;

  const uid = `${selectedMessage.value.p}-${selectedMessage.value.o}`;
  const index = sortedMessages.value.findIndex((m) => m.uid === uid);
  if (index >= 0) {
    // 使用虚拟滚动的 scrollToItem 方法
    scroller.scrollToItem(index);
  }
}

// 清除时间筛选
function clearTimeFilters() {
  filters.startTime = '';
  filters.endTime = '';
}

// 格式化日期时间输入（确保秒级精度）
// 支持多种输入格式：YYYY-MM-DD HH:mm:ss, YYYY/MM/DD HH:mm:ss, YYYY-MM-DDTHH:mm:ss 等
function formatDateTime(field: 'startTime' | 'endTime') {
  const input = filters[field];
  if (!input) return;

  const date = parseDateTime(input);
  if (date) {
    const pad = (n: number) => String(n).padStart(2, '0');
    filters[field] = `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
  }
}

// 解析日期时间字符串，支持多种格式
function parseDateTime(input: string): Date | null {
  // 尝试直接解析
  const date = new Date(input);
  if (!isNaN(date.getTime())) {
    return date;
  }

  // 尝试替换分隔符后解析 (YYYY-MM-DD HH:mm:ss -> YYYY-MM-DDTHH:mm:ss)
  const normalized = input.replace(' ', 'T').replace('/', '-g');
  const date2 = new Date(normalized);
  if (!isNaN(date2.getTime())) {
    return date2;
  }

  return null;
}

// 设置预设时间范围
function setPresetTime(minutes: number) {
  const now = new Date();
  // 时间窗口：[now - 2×X, now - X]
  // 例如 "5分" → start=now-10min, end=now-5min（查询 5~10 分钟前的数据）
  const start = new Date(now.getTime() - minutes * 2 * 60 * 1000);
  const end = new Date(now.getTime() - minutes * 60 * 1000);

  // 格式化为文本输入框格式 (YYYY-MM-DD HH:mm:ss)
  const toLocalString = (date: Date) => {
    const pad = (n: number) => String(n).padStart(2, '0');
    return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
  };

  filters.startTime = toLocalString(start);
  filters.endTime = toLocalString(end);
  showTimeFilters.value = true;
}

// 处理键盘 Ctrl+A 事件，选中 Key 或 Value 内容
function handleSelectAll() {
  if (!selectedMessage.value) return;

  // 根据当前焦点位置决定选中 Key 还是 Value
  let preElement: HTMLElement | null | undefined = null;

  // 检查当前焦点是否在 Key 或 Value 区域
  const activeElement = document.activeElement;
  const isKeyFocused = keyPreRef.value && (activeElement === keyPreRef.value || keyPreRef.value.contains(activeElement));
  const isValueFocused = valuePreRef.value && (activeElement === valuePreRef.value || valuePreRef.value.contains(activeElement));

  // 如果 Key 区域有焦点且有 Key 内容，选中 Key
  if (isKeyFocused && selectedMessage.value.key) {
    preElement = keyPreRef.value;
  }
  // 如果 Value 区域有焦点，选中 Value
  else if (isValueFocused) {
    preElement = valuePreRef.value;
  }
  // 没有焦点时，默认选中 Value 内容
  else if (valuePreRef.value) {
    preElement = valuePreRef.value;
  }
  // 降级方案：如果没有 Value 但有 Key，选中 Key
  else if (keyPreRef.value && selectedMessage.value.key) {
    preElement = keyPreRef.value;
  }

  if (preElement) {
    const range = document.createRange();
    range.selectNodeContents(preElement);
    const selection = window.getSelection();
    selection?.removeAllRanges();
    selection?.addRange(range);
  }
}

// 格式化值为不同格式
function formatValue(value: string | null, format: 'json' | 'raw' | 'hex'): string {
  if (!value) return 'null';

  if (format === 'json') {
    return formatJson(value);
  } else if (format === 'hex') {
    try {
      const bytes = new TextEncoder().encode(value);
      return Array.from(bytes)
        .map(b => b.toString(16).padStart(2, '0'))
        .join(' ');
    } catch {
      return value;
    }
  }
  return value;
}

// JSON 语法高亮 - 使用模板高亮
function highlightJson(json: string): string {
  // 读取 jsonHighlightRefresh 以建立依赖关系，当模板变化时强制重新计算
  void jsonHighlightRefresh.value;
  // 不传递 isDark，让函数直接从 DOM 获取当前主题
  return highlightJsonWithTemplate(json);
}

// Detail panel Ctrl+F search
function handleDetailSearch() {
  detailSearchActive.value = true;
  detailSearchQuery.value = '';
  detailMatchIndex.value = 0;
  detailMatchCount.value = 0;
  // Wait for DOM update then focus input
  setTimeout(() => {
    detailSearchInputRef.value?.focus();
  }, 50);
}

function closeDetailSearch() {
  detailSearchActive.value = false;
  detailSearchQuery.value = '';
  // Remove all highlights
  if (detailContentRef.value) {
    removeSearchHighlights(detailContentRef.value);
  }
}

function removeSearchHighlights(container: HTMLElement) {
  // Restore original text by unwrapping all <mark> elements
  const marks = container.querySelectorAll('mark.search-highlight');
  marks.forEach((mark) => {
    const text = document.createTextNode(mark.textContent || '');
    mark.parentNode?.replaceChild(text, mark);
  });
  // Also remove any selection class
  const selected = container.querySelectorAll('.search-match-active');
  selected.forEach((el) => el.classList.remove('search-match-active'));
}

function highlightTextInElement(container: HTMLElement, query: string) {
  removeSearchHighlights(container);
  if (!query) {
    detailMatchCount.value = 0;
    detailMatchIndex.value = 0;
    return;
  }

  // 首先合并相邻的文本节点，确保搜索能正确处理跨节点的内容
  container.normalize();

  const lowerQuery = query.toLowerCase();
  // Only search within leaf text nodes that are not inside <button>, <input>, <select>
  const textNodes: Text[] = [];
  const walker = document.createTreeWalker(container, NodeFilter.SHOW_TEXT, {
    acceptNode: (node) => {
      const parent = node.parentElement;
      if (!parent) return NodeFilter.FILTER_REJECT;
      // Skip buttons, inputs, and already-highlighted content
      if (parent.closest('button, input, select, textarea')) return NodeFilter.FILTER_REJECT;
      if (parent.classList.contains('search-highlight-processed')) return NodeFilter.FILTER_REJECT;
      return NodeFilter.FILTER_ACCEPT;
    }
  });

  while (walker.nextNode()) {
    textNodes.push(walker.currentNode as Text);
  }

  let matchIndex = 0;
  let totalMatches = 0;
  const ranges: Range[] = [];

  textNodes.forEach((node) => {
    const text = node.textContent || '';
    const lowerText = text.toLowerCase();
    let startIndex = 0;
    while (true) {
      const pos = lowerText.indexOf(lowerQuery, startIndex);
      if (pos === -1) break;
      const range = document.createRange();
      range.setStart(node, pos);
      range.setEnd(node, pos + query.length);
      ranges.push(range);
      totalMatches++;
      startIndex = pos + 1;
    }
  });

  // Wrap matches in <mark> elements (reverse order to not break positions)
  for (let i = ranges.length - 1; i >= 0; i--) {
    const r = ranges[i];
    if (!r) continue;
    const mark = document.createElement('mark');
    mark.className = 'search-highlight search-highlight-processed';
    mark.style.cssText = 'background:#fde68a;color:inherit;border-radius:1px;padding:0;';
    try {
      r.surroundContents(mark);
    } catch {
      // If range spans multiple nodes, skip
    }
  }

  detailMatchCount.value = totalMatches;
  if (totalMatches > 0) {
    detailMatchIndex.value = 1;
    highlightActiveMatch(container, 0);
  }
}

function highlightActiveMatch(container: HTMLElement, index: number) {
  // Remove previous active highlight
  const prev = container.querySelector('.search-match-active');
  prev?.classList.remove('search-match-active');

  const marks = container.querySelectorAll('mark.search-highlight');
  if (marks.length === 0) return;

  const mark = marks[index % marks.length] as HTMLElement;
  mark.style.background = '#f59e0b';
  mark.style.color = '#fff';
  mark.classList.add('search-match-active');
  mark.scrollIntoView({ block: 'nearest', inline: 'nearest' });
}

function updateDetailSearch() {
  if (!detailContentRef.value) return;
  if (!detailSearchQuery.value) {
    removeSearchHighlights(detailContentRef.value);
    detailMatchCount.value = 0;
    detailMatchIndex.value = 0;
    return;
  }
  highlightTextInElement(detailContentRef.value, detailSearchQuery.value);
}

function detailSearchNext() {
  if (!detailContentRef.value || detailMatchCount.value === 0) return;
  detailMatchIndex.value = (detailMatchIndex.value % detailMatchCount.value) + 1;
  highlightActiveMatch(detailContentRef.value, detailMatchIndex.value - 1);
}

function detailSearchPrev() {
  if (!detailContentRef.value || detailMatchCount.value === 0) return;
  detailMatchIndex.value = detailMatchIndex.value <= 1 ? detailMatchCount.value : detailMatchIndex.value - 1;
  highlightActiveMatch(detailContentRef.value, detailMatchIndex.value - 1);
}

// 监听模板变化事件
function handleTemplateChange(_event: CustomEvent) {
  clearTemplateCache();
  // 增加触发器值，强制 computed 重新计算
  jsonHighlightRefresh.value++;
}

function copyKey() {
  if (!selectedMessage.value?.k) return;
  navigator.clipboard.writeText(selectedMessage.value.k).then(() => {
    showSuccess(`${t.value.messages.key} ${t.value.messages.copied}`, 2000);
  });
}

function copyValue() {
  if (!selectedMessage.value?.v) return;
  const text = formatValue(selectedMessage.value.v, valueViewFormat.value);
  navigator.clipboard.writeText(text).then(() => {
    showSuccess(`${t.value.messages.value} ${t.value.messages.copied}`, 2000);
  });
}

function copyMessageValue(msg: any) {
  if (!msg?.v) return;
  // 默认按 JSON 格式化复制
  const text = formatValue(msg.v, 'json');
  navigator.clipboard.writeText(text).then(() => {
    showSuccess(`${t.value.messages.value} ${t.value.messages.copied}`, 2000);
  });
}

onMounted(async () => {
  // 加载设置（包括 max_messages）
  await loadSettings();

  // 优先使用 props 传入的 cluster 和 topic
  if (props.cluster) {
    selectedCluster.value = props.cluster;
  }
  if (props.topic) {
    selectedTopic.value = props.topic;
  }

  // 如果 props 没有，从 URL 参数获取
  if (!selectedCluster.value || !selectedTopic.value) {
    const { cluster, topic, partition } = route.query;
    if (cluster && typeof cluster === 'string') {
      selectedCluster.value = cluster;
    }
    if (topic && typeof topic === 'string') {
      selectedTopic.value = topic;
    }
    if (partition && typeof partition === 'string') {
      const partitionNum = parseInt(partition, 10);
      if (!isNaN(partitionNum)) {
        selectedPartition.value = partitionNum;
      }
    }
  }

  // 加载分区信息并自动查询
  if (selectedCluster.value && selectedTopic.value) {
    await loadPartitions();
    // 记录浏览历史
    recordHistory();
    await queryMessages();
  }

  // 添加键盘事件监听
  document.addEventListener('keydown', handleKeyNavigation);

  // 监听模板变化事件
  window.addEventListener('json-highlight-changed', handleTemplateChange as EventListener);
});

// 监听 props 变化
watch(() => props.cluster, async (newCluster, oldCluster) => {
  if (newCluster && newCluster !== selectedCluster.value) {
    stopQuery();
    resetSearchSession();
    resetBrowseSession();
    selectedCluster.value = newCluster;
    const topicAtStart = selectedTopic.value;
    await loadPartitions();
    if (selectedCluster.value !== newCluster || selectedTopic.value !== topicAtStart) return;
    if (selectedCluster.value && selectedTopic.value) {
      // 记录浏览历史
      recordHistory();
      await queryMessages();
    }
  }
});

watch(() => props.topic, async (newTopic, oldTopic) => {
  if (newTopic && newTopic !== selectedTopic.value) {
    stopQuery();
    resetSearchSession();
    resetBrowseSession();
    selectedTopic.value = newTopic;
    const clusterAtStart = selectedCluster.value;
    selectedPartition.value = 'all';
    partitions.value = [];
    messages.value = [];
    await loadPartitions();
    if (selectedTopic.value !== newTopic || selectedCluster.value !== clusterAtStart) return;
    if (selectedCluster.value && selectedTopic.value) {
      // 记录浏览历史
      recordHistory();
      await queryMessages();
    }
  }
});

// 监听路由参数变化（从左侧菜单树点击分区）
watch(() => route.query.partition, async (partition, oldPartition) => {
  let nextPartition: string | number = 'all';
  if (partition && typeof partition === 'string') {
    const partitionNum = parseInt(partition, 10);
    if (!isNaN(partitionNum)) {
      nextPartition = partitionNum;
    }
  }
  if (selectedPartition.value === nextPartition) return;
  selectedPartition.value = nextPartition;
  // 活动分页/搜索不能因 loading 直接丢掉分区切换；先取消旧请求再按新条件查询。
  if (selectedCluster.value && selectedTopic.value) {
    stopQuery();
    await queryMessages();
  }
});

onUnmounted(() => {
  if (loading.value) {
    stopQuery();
  }
  stopResize();
  stopColumnResize();
  closeDetailSearch();
  // 移除键盘事件监听
  document.removeEventListener('keydown', handleKeyNavigation);
  // 移除模板变化事件监听
  window.removeEventListener('json-highlight-changed', handleTemplateChange as EventListener);
});

// Close detail search when selected message changes
watch(selectedMessage, () => {
  closeDetailSearch();
});

// 加载设置（从数据库）
async function loadSettings() {
  try {
    const settings = await apiClient.getSettings(['messages.max_messages']);
    for (const setting of settings) {
      if (setting.key === 'messages.max_messages') {
        const savedMax = parseInt(setting.value, 10);
        if (!isNaN(savedMax) && savedMax >= 1 && savedMax <= 10000) {
          maxMessages.value = savedMax;
        }
      }
    }
  } catch (e) {
    // 静默失败 - 使用默认值
    console.debug('Settings load failed (using defaults):', (e as { message?: string }).message);
  }
}

// 保存 max_messages 设置到数据库
async function saveMaxMessagesSetting() {
  try {
    await apiClient.updateSetting('messages.max_messages', maxMessages.value.toString());
  } catch (e) {
    console.error('Failed to save max_messages setting:', e);
  }
}

// 监听 max_messages 变化，自动保存
watch(() => maxMessages.value, () => {
  saveMaxMessagesSetting();
});

// 拖动调整高度
let isResizing = false;
let startY = 0;
let startHeight = 0;

function startResize(e: MouseEvent) {
  isResizing = true;
  startY = e.clientY;
  startHeight = panelHeight.value;
  document.addEventListener('mousemove', onResize);
  document.addEventListener('mouseup', stopResize);
  e.preventDefault();
}

function onResize(e: MouseEvent) {
  if (!isResizing) return;
  const delta = startY - e.clientY; // 向上拖动增加高度
  const newHeight = startHeight + delta;
  panelHeight.value = Math.max(150, Math.min(600, newHeight)); // 限制高度范围 150-600px
}

function stopResize() {
  isResizing = false;
  document.removeEventListener('mousemove', onResize);
  document.removeEventListener('mouseup', stopResize);
}
</script>

<style scoped>
.message-query-tool {
  display: flex;
  flex-direction: column;
  height: 100%;
}

.toolbar {
  flex-shrink: 0;
}

.status-bar {
  flex-shrink: 0;
}

.detail-panel {
  flex-shrink: 0;
}

.resize-handle {
  user-select: none;
}

.resizer {
  position: relative;
  flex-shrink: 0;
  align-self: stretch;
}

.resizer::after {
  content: '';
  position: absolute;
  top: 0;
  bottom: 0;
  left: 50%;
  width: 4px;
  transform: translateX(-50%);
}

pre {
  white-space: pre-wrap;
  word-break: break-all;
}

@keyframes fadeIn {
  from {
    opacity: 0;
    transform: translateY(-4px);
  }
  to {
    opacity: 1;
    transform: translateY(0);
  }
}

.animate-fadeIn {
  animation: fadeIn 0.2s ease-out;
}
.vue-recycle-scroller {
  position: relative;
}

.vue-recycle-scroller__item-wrapper {
  flex: 1;
}

.vue-recycle-scroller__item-view {
  position: absolute;
  top: 0;
  left: 0;
}
</style>

<style>
/* JSON 语法高亮样式已移至全局样式文件 */
</style>
