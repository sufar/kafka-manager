export interface MessageQueryMountSteps {
  loadSettings: () => Promise<void>;
  /** Initialize cluster/topic inputs and return whether an automatic query is required. */
  initializeInputs: () => boolean;
  loadPartitions: () => Promise<void>;
  recordHistory: () => void;
  queryMessages: () => Promise<void>;
  addGlobalListeners: () => void;
}

/**
 * Run the asynchronous mount sequence only while its component is alive.
 * Vue does not cancel an async onMounted callback when the component unmounts,
 * so every continuation must be checked before starting the next operation.
 */
export async function runMessageQueryMount(
  isDisposed: () => boolean,
  steps: MessageQueryMountSteps,
): Promise<void> {
  if (isDisposed()) return;
  await steps.loadSettings();
  if (isDisposed()) return;

  if (steps.initializeInputs()) {
    await steps.loadPartitions();
    if (isDisposed()) return;

    steps.recordHistory();
    await steps.queryMessages();
    if (isDisposed()) return;
  }

  if (!isDisposed()) {
    steps.addGlobalListeners();
  }
}
