import type { ReactNode } from 'react';

export function PreferenceGroup({ id, title, icon, children }: { id: string; title: string; icon: ReactNode; children: ReactNode }) {
  return <section className="preference-group" aria-labelledby={id}>
    <h2 id={id}>{icon}{title}</h2>
    <div className="preference-rows">{children}</div>
  </section>;
}

export function PreferenceRow({ id, title, description, children }: { id?: string; title: string; description?: string; children: ReactNode }) {
  return <div className="preference-row">
    <div className="preference-copy"><span id={id}>{title}</span>{description && <small>{description}</small>}</div>
    <div className="preference-control">{children}</div>
  </div>;
}

export function PreferenceToggle({ label, checked, disabled, onChange }: { label: string; checked: boolean; disabled?: boolean; onChange: (checked: boolean) => void }) {
  return <input className="preference-switch" aria-label={label} type="checkbox" role="switch" checked={checked} disabled={disabled}
    onChange={(event) => onChange(event.target.checked)} />;
}

export type PreferenceFeedback = { message: string; failed?: boolean };

export function PreferenceStatus({ feedback }: { feedback?: PreferenceFeedback }) {
  return feedback ? <p className={feedback.failed ? 'error' : 'fine preference-saved'} role={feedback.failed ? 'alert' : 'status'}>{feedback.message}</p> : null;
}
