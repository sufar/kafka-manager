export type MessageSearchScope = 'all' | 'key' | 'value';

export interface MessageFilterFields {
  k: string | null;
  v: string | null;
}

function includesKeyword(value: string | null, keyword: string): boolean {
  return value?.toLowerCase().includes(keyword) ?? false;
}

/** 仅过滤调用方已经加载的消息，不产生任何查询请求。 */
export function filterMessagesByKeyword<T extends MessageFilterFields>(
  messages: T[],
  keyword: string,
  scope: MessageSearchScope,
): T[] {
  const normalizedKeyword = keyword.trim().toLowerCase();
  if (!normalizedKeyword) return messages;

  return messages.filter((message) => {
    if (scope !== 'value' && includesKeyword(message.k, normalizedKeyword)) return true;
    return scope !== 'key' && includesKeyword(message.v, normalizedKeyword);
  });
}
