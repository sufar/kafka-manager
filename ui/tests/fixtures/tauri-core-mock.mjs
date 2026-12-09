export class Channel {
  constructor() {
    this.onmessage = () => {};
    globalThis.__messageStreamTauriMock.channels.push(this);
  }
}

export function invoke(command, args) {
  return globalThis.__messageStreamTauriMock.invoke(command, args);
}
