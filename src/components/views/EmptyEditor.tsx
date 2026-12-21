import { useState } from 'react';
import { open } from '@tauri-apps/plugin-dialog';
import { useTranslation } from 'react-i18next';
import { toast } from 'react-toastify';
import { useSettingsStore } from '../../store/useSettingsStore';
import { formatKeyCode, getEffectiveCombo, KEYBIND_DEFINITIONS } from '../../utils/keyboardUtils';
import Button from '../ui/Button';

const paste = KEYBIND_DEFINITIONS.find((definition) => definition.action === 'paste_adjustments')!;

export default function EmptyEditor({ openPaths }: { openPaths(paths: string[]): Promise<void> | undefined }) {
  const { t } = useTranslation();
  const platform = useSettingsStore((s) => s.osPlatform);
  const keybinds = useSettingsStore((s) => s.appSettings?.keybinds);
  const [opening, setOpening] = useState(false);
  const shortcut = getEffectiveCombo(paste, keybinds, platform)
    .map((key) => formatKeyCode(key, platform))
    .join('+');

  const choose = async () => {
    setOpening(true);
    try {
      const formats = useSettingsStore.getState().supportedTypes;
      const extensions = [...(formats?.raw ?? []), ...(formats?.nonRaw ?? [])];
      const paths = await open({
        multiple: true,
        directory: false,
        filters: extensions.length
          ? [
              {
                name: t('intake.openImages'),
                extensions: [...new Set(extensions.flatMap((ext) => [ext.toLowerCase(), ext.toUpperCase()]))],
              },
            ]
          : undefined,
      });
      if (paths?.length) await openPaths(paths);
    } catch (error) {
      toast.error(t('intake.openFailed', { error: String(error) }));
    } finally {
      setOpening(false);
    }
  };

  return (
    <div className="flex flex-1 min-h-0 overflow-auto rounded-lg bg-bg-secondary p-4">
      <div className="m-auto flex max-w-[420px] flex-col items-center gap-2 text-center">
        <h1 className="text-[22px] font-semibold">{t('intake.start')}</h1>
        {shortcut && <p className="text-sm text-text-secondary">{t('intake.pasteHint', { shortcut })}</p>}
        <Button className="mt-2.5" disabled={opening} onClick={choose}>
          {t('intake.openImages')}
        </Button>
      </div>
    </div>
  );
}
