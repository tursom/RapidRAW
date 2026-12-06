import { useEffect } from 'react';
import { useTranslation } from 'react-i18next';
import { FolderOpen } from 'lucide-react';
import Button from '../../ui/Button';
import Text from '../../ui/Text';
import { TextColors, TextVariants } from '../../../types/typography';
import { useSettingsStore } from '../../../store/useSettingsStore';
import { useStorageLocationStore } from '../../../store/useStorageLocationStore';
import { formatBytes } from '../../../utils/formatBytes';

export default function StorageLocationSettings() {
  const { t } = useTranslation();
  const platform = useSettingsStore((state) => state.osPlatform);
  const storage = useStorageLocationStore();
  const { info, working, error, dialog } = storage;
  const desktop = ['windows', 'macos', 'linux'].includes(platform);

  useEffect(() => {
    if (desktop) void useStorageLocationStore.getState().refresh();
  }, [desktop]);

  if (!desktop) return null;
  const secondary = 'bg-surface text-text-primary! border border-border-color text-sm';
  const disabled = !storage.eventsReady || working || info?.busy || dialog !== null;

  return (
    <section className="space-y-3" aria-label={t('storageLocation.title')}>
      <Text variant={TextVariants.heading}>{t('storageLocation.title')}</Text>
      {info ? (
        <>
          <div className="rounded-md border border-border-color bg-bg-primary p-3 text-sm break-all text-text-primary select-text">
            {info.currentPath}
          </div>
          <Text variant={TextVariants.small}>
            {t('storageLocation.usage', { size: formatBytes(info.bytes, t, 1) })} {t('storageLocation.description')}
          </Text>
          {info.custom && <Text variant={TextVariants.small}>{t('storageLocation.uninstallNote')}</Text>}
          <div className="flex flex-wrap gap-2">
            <Button className={secondary} disabled={disabled} onClick={() => void storage.openFolder()}>
              <FolderOpen size={14} />
              {t('storageLocation.open')}
            </Button>
            <Button className={secondary} disabled={disabled} onClick={() => void storage.openChange()}>
              {t('storageLocation.change')}
            </Button>
            {info.custom && (
              <Button className={secondary} disabled={disabled} onClick={() => void storage.restoreDefault()}>
                {t('storageLocation.restoreDefault')}
              </Button>
            )}
          </div>
          {info.pendingCleanup && (
            <div className="space-y-2 pt-2">
              <Text variant={TextVariants.small} className="text-amber-500!">
                {t('storageLocation.oldData', { size: formatBytes(info.pendingCleanup.bytes, t, 1) })}
              </Text>
              {info.pendingCleanup.paths.map((path) => (
                <div key={path} className="text-sm break-all text-text-secondary select-text">
                  {path}
                </div>
              ))}
              <Button className={secondary} disabled={disabled} onClick={storage.requestCleanup}>
                {t('storageLocation.deleteOld')}
              </Button>
            </div>
          )}
        </>
      ) : (
        <Button className={secondary} onClick={() => void storage.refresh()}>
          {t('storageLocation.refresh')}
        </Button>
      )}
      {error && (
        <Text variant={TextVariants.small} color={TextColors.error} role="alert">
          {error}
        </Text>
      )}
    </section>
  );
}
