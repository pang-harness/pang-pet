/**
 * 版本更新亮点卡片
 *
 * 展示在桌宠窗口的浮层里：一条亮点（标题 + 2-3 条短句）加一个「知道了」。
 * 只负责渲染与回调，是否展示、何时记录已读由 `featureReminders.ts` 与
 * `App.tsx` 决定，便于分别测试。
 */

import type { FeatureReminder as FeatureReminderModel } from "../core/featureReminders";
import "./FeatureReminder.css";

export function FeatureReminder({ reminder, onDismiss }: {
  reminder: FeatureReminderModel;
  onDismiss: () => void;
}) {
  return (
    <section className="feature-reminder" role="dialog" aria-label="版本更新亮点">
      <header className="feature-reminder-head">
        <span className="feature-reminder-badge">新</span>
        <strong className="feature-reminder-title">{reminder.title}</strong>
      </header>

      <ul className="feature-reminder-list">
        {reminder.bullets.map((bullet, index) => (
          // 这里的亮点文案是静态展示列表，不会在运行时增删重排，用位置 key 可避免重复文案冲突。
          <li key={`${reminder.id}-${index}`}>{bullet}</li>
        ))}
      </ul>

      <footer className="feature-reminder-foot">
        {reminder.version && <span className="feature-reminder-version">v{reminder.version}</span>}
        <button type="button" className="feature-reminder-dismiss" onClick={onDismiss}>
          知道了
        </button>
      </footer>
    </section>
  );
}
