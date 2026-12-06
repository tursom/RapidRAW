import { useEffect, useLayoutEffect, useRef } from 'react';
import { createPortal } from 'react-dom';
import { listen } from '@tauri-apps/api/event';
import { useTranslation } from 'react-i18next';
import { Loader2 } from 'lucide-react';
import Button from '../ui/Button';
import Text from '../ui/Text';
import { TextColors, TextVariants } from '../../types/typography';
import { useSettingsStore } from '../../store/useSettingsStore';
import { StorageLocationProgress, useStorageLocationStore } from '../../store/useStorageLocationStore';
import { formatBytes } from '../../utils/formatBytes';

const isDesktop = (platform: string) => ['windows', 'macos', 'linux'].includes(platform);
const focusableSelector = 'button:not(:disabled), [href], input:not(:disabled), [tabindex="0"]';

function Path({ children }: { children: string }) {
  return (
    <div className="rounded-md border border-border-color bg-bg-primary p-3 text-sm break-all select-text">
      {children}
    </div>
  );
}

export default function StorageLocationModal() {
  const { t } = useTranslation();
  const platform = useSettingsStore((state) => state.osPlatform);
  const settingsReady = useSettingsStore((state) => state.appSettings !== null);
  const storage = useStorageLocationStore();
  const { dialog, info, plan, working, progress, cancelRequested, error } = storage;
  const dialogRef = useRef<HTMLDivElement>(null);
  const backdropPointer = useRef<number | null>(null);
  const open = isDesktop(platform) && dialog !== null;

  // Register before passive effects in SettingsPanel and SpeedEdit. Check live store state so
  // the first key following a click is blocked even before React renders the dialog.
  useLayoutEffect(() => {
    const swallowed = new Set<string>();
    const handleKey = (event: KeyboardEvent) => {
      const current = useStorageLocationStore.getState();
      const active = isDesktop(useSettingsStore.getState().osPlatform) && current.dialog !== null;
      if (!active && !(event.type === 'keyup' && swallowed.has(event.code))) return;
      event.stopImmediatePropagation();
      if (event.type === 'keyup') {
        swallowed.delete(event.code);
      } else {
        swallowed.add(event.code);
      }
      const element = dialogRef.current;
      const targetIsButton = event.target instanceof HTMLButtonElement && element?.contains(event.target);
      // Native button activation still produces a click, without dispatching shortcuts below it.
      if (targetIsButton && ['Enter', ' '].includes(event.key)) return;
      if ((event.ctrlKey || event.metaKey) && event.code === 'KeyC') return;
      event.preventDefault();
      if (!active || event.type !== 'keydown') return;
      if (event.key === 'Escape') current.close();
      if (event.key === 'Tab' && element) {
        const targets = Array.from(element.querySelectorAll<HTMLElement>(focusableSelector));
        const index = targets.indexOf(document.activeElement as HTMLElement);
        const next = event.shiftKey
          ? index <= 0
            ? targets.length - 1
            : index - 1
          : index < 0 || index === targets.length - 1
            ? 0
            : index + 1;
        (targets[next] ?? element).focus();
      }
    };
    window.addEventListener('keydown', handleKey, true);
    window.addEventListener('keyup', handleKey, true);
    return () => {
      window.removeEventListener('keydown', handleKey, true);
      window.removeEventListener('keyup', handleKey, true);
    };
  }, []);

  useEffect(() => {
    if (!isDesktop(platform) || !settingsReady) return;
    let disposed = false;
    const unlisten: Array<() => void> = [];
    const connect = async () => {
      try {
        const subscriptions = await Promise.allSettled([
          listen<StorageLocationProgress>('storage-location-progress', ({ payload }) => {
            useStorageLocationStore.getState().receiveProgress(payload);
          }),
          listen<string>('storage-location-error', ({ payload }) => {
            useStorageLocationStore.getState().reportError(payload);
          }),
        ]);
        for (const subscription of subscriptions) {
          if (subscription.status === 'fulfilled') {
            if (disposed) subscription.value();
            else unlisten.push(subscription.value);
          } else if (!disposed) {
            useStorageLocationStore.getState().reportError(subscription.reason);
          }
        }
        // Do not offer migration until progress/error subscriptions are available.
        if (subscriptions.some((subscription) => subscription.status === 'rejected')) return;
        if (!disposed) useStorageLocationStore.setState({ eventsReady: true });
        if (!disposed) await useStorageLocationStore.getState().refresh();
      } catch (failure) {
        if (!disposed) useStorageLocationStore.getState().reportError(failure);
      }
    };
    void connect();
    return () => {
      disposed = true;
      useStorageLocationStore.setState({ eventsReady: false });
      unlisten.forEach((stop) => stop());
    };
  }, [platform, settingsReady]);

  useLayoutEffect(() => {
    if (!open) return;
    const previousFocus = document.activeElement;
    const root = document.getElementById('root');
    const wasInert = root?.inert ?? false;
    if (root) root.inert = true;
    // Finish an in-flight pointer/nudge gesture before blocking the editor's input.
    window.dispatchEvent(new Event('blur'));
    dialogRef.current?.focus({ preventScroll: true });
    return () => {
      if (root) root.inert = wasInert;
      if (previousFocus instanceof HTMLElement && previousFocus.isConnected)
        previousFocus.focus({ preventScroll: true });
    };
  }, [open]);

  useLayoutEffect(() => {
    if (open && !dialogRef.current?.contains(document.activeElement)) {
      dialogRef.current?.focus({ preventScroll: true });
    }
  }, [dialog, working, open]);

  if (!open) return null;

  const bytes = (value: number) => formatBytes(value, t, 1);
  const cleanup = info?.pendingCleanup;
  const title =
    dialog === 'first'
      ? t('storageLocation.firstTitle')
      : dialog === 'progress'
        ? t('storageLocation.movingTitle')
        : dialog === 'cleanup'
          ? t('storageLocation.cleanupTitle')
          : dialog === 'delete'
            ? t('storageLocation.deleteTitle')
            : plan?.existing && dialog === 'confirm'
              ? t('storageLocation.existingTitle')
              : t('storageLocation.changeTitle');
  const cancellable = !['publishing', 'restarting', 'failed', 'cancelled'].includes(progress.phase);
  const percentage = progress.totalBytes > 0 ? Math.min(100, (progress.copiedBytes / progress.totalBytes) * 100) : 0;
  const phaseLabel = cancelRequested
    ? t('storageLocation.cancelling')
    : progress.phase === 'flushing'
      ? t('storageLocation.saving')
      : ['verifying', 'checkingsource'].includes(progress.phase)
        ? t('storageLocation.verifying')
        : progress.phase === 'publishing'
          ? t('storageLocation.finishing')
          : progress.phase === 'restarting'
            ? t('storageLocation.restarting')
            : t('storageLocation.copying');
  const secondary = 'bg-surface text-text-primary! border border-border-color text-sm';

  return createPortal(
    <div
      className="fixed inset-0 z-[20000] flex items-center justify-center bg-black/50 backdrop-blur-xs p-4"
      data-storage-location-overlay
      onPointerDown={(event) => {
        backdropPointer.current = event.target === event.currentTarget && event.button === 0 ? event.pointerId : null;
      }}
      onPointerUp={(event) => {
        if (event.target === event.currentTarget && backdropPointer.current === event.pointerId) storage.close();
        backdropPointer.current = null;
      }}
      onPointerCancel={() => {
        backdropPointer.current = null;
      }}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby="storage-location-title"
        aria-busy={working}
        tabIndex={-1}
        ref={dialogRef}
        className="w-full max-w-lg max-h-[90vh] overflow-y-auto rounded-lg bg-surface p-6 text-text-primary shadow-xl outline-hidden space-y-4"
      >
        <Text as="h2" id="storage-location-title" variant={TextVariants.heading} color={TextColors.primary}>
          {title}
        </Text>
        {dialog === 'first' && (
          <>
            <Text>{t('storageLocation.firstDescription')}</Text>
            <Path>{plan?.firstRun ? plan.to : (info?.firstRunTarget ?? '')}</Path>
            {plan?.firstRun && plan.existing && (
              <Text className="text-amber-500!">{t('storageLocation.existingDescription')}</Text>
            )}
            {plan?.firstRun && plan.removable && (
              <Text className="text-amber-500!">{t('storageLocation.removableWarning')}</Text>
            )}
            <Button className={secondary} disabled={working} onClick={() => void storage.chooseFolder()}>
              {t('storageLocation.choose')}
            </Button>
            <div className="flex justify-end flex-wrap gap-2 pt-2">
              <Button className={secondary} disabled={working} onClick={() => void storage.stayDefault()}>
                {t('storageLocation.stayDefault')}
              </Button>
              <Button disabled={working} onClick={() => void storage.continueFirst()}>
                {t('storageLocation.continue')}
              </Button>
            </div>
          </>
        )}
        {dialog === 'choose' && <Text>{t('storageLocation.selecting')}</Text>}
        {dialog === 'confirm' && plan && (
          <>
            {!plan.existing && (
              <>
                <Text variant={TextVariants.small}>{t('storageLocation.from')}</Text>
                <Path>{plan.from}</Path>
                <Text variant={TextVariants.small}>{t('storageLocation.to')}</Text>
              </>
            )}
            <Path>{plan.to}</Path>
            <Text>
              {plan.existing
                ? t('storageLocation.existingDescription')
                : t('storageLocation.confirmDescription', { size: bytes(plan.bytes) })}
            </Text>
            {plan.removable && <Text className="text-amber-500!">{t('storageLocation.removableWarning')}</Text>}
            <div className="flex justify-end flex-wrap gap-2 pt-2">
              <Button className={secondary} disabled={working} onClick={() => storage.close()}>
                {t('storageLocation.cancel')}
              </Button>
              <Button className={secondary} disabled={working} onClick={() => void storage.chooseFolder()}>
                {t('storageLocation.chooseAgain')}
              </Button>
              <Button disabled={working} onClick={() => void storage.start()}>
                {plan.existing ? t('storageLocation.useExisting') : t('storageLocation.start')}
              </Button>
            </div>
          </>
        )}
        {dialog === 'progress' && (
          <>
            <Text>{t('storageLocation.movingDescription')}</Text>
            <Path>{plan?.to ?? info?.currentPath ?? ''}</Path>
            <progress className="w-full h-2 accent-accent" max={100} value={percentage} aria-label={phaseLabel} />
            <Text aria-live="polite">{phaseLabel}</Text>
            {progress.totalBytes > 0 && (
              <Text variant={TextVariants.small}>
                {t('storageLocation.progressBytes', {
                  copied: bytes(progress.copiedBytes),
                  total: bytes(progress.totalBytes),
                })}
              </Text>
            )}
            <div className="flex justify-end pt-2">
              <Button
                className={secondary}
                disabled={!cancellable || cancelRequested}
                onClick={() => void storage.cancel()}
              >
                {t('storageLocation.cancel')}
              </Button>
            </div>
          </>
        )}
        {(dialog === 'cleanup' || dialog === 'delete') && cleanup && (
          <>
            {dialog === 'cleanup' && (
              <>
                <Text>{t('storageLocation.nowUsing')}</Text>
                <Path>{info!.currentPath}</Path>
              </>
            )}
            <Text>{t('storageLocation.cleanupDescription', { size: bytes(cleanup.bytes) })}</Text>
            {cleanup.paths.map((path) => (
              <Path key={path}>{path}</Path>
            ))}
            {dialog === 'delete' && <Text className="text-amber-500!">{t('storageLocation.deleteWarning')}</Text>}
            <div className="flex justify-end flex-wrap gap-2 pt-2">
              <Button
                className={secondary}
                disabled={working}
                onClick={() => (dialog === 'cleanup' ? void storage.cleanup(false) : storage.close())}
              >
                {dialog === 'cleanup' ? t('storageLocation.keep') : t('storageLocation.cancel')}
              </Button>
              <Button className="text-sm" disabled={working} onClick={() => void storage.cleanup(true)}>
                {t('storageLocation.delete')}
              </Button>
            </div>
          </>
        )}
        {working && dialog !== 'progress' && <Loader2 size={18} className="animate-spin" aria-hidden="true" />}
        {error && (
          <Text color={TextColors.error} role="alert">
            {error}
          </Text>
        )}
      </div>
    </div>,
    document.body,
  );
}
