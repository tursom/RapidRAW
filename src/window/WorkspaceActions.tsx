import { Settings } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { JobsMenu } from '../components/panel/library/LibraryHeader';
import { useUIStore } from '../store/useUIStore';

export default function WorkspaceActions() {
  const { t } = useTranslation();
  const isOpen = useUIStore((state) => state.isSettingsOpen);
  return (
    <div className="flex shrink-0 items-center gap-1 px-1" data-workspace-actions>
      <JobsMenu />
      <button
        type="button"
        className="inline-flex size-8 items-center justify-center rounded-full text-text-secondary hover:bg-surface hover:text-text-primary"
        aria-label={t('settings.title')}
        aria-expanded={isOpen}
        data-tooltip={t('settings.title')}
        onClick={() => useUIStore.getState().setUI({ isSettingsOpen: !isOpen })}
      >
        <Settings size={18} />
      </button>
    </div>
  );
}
