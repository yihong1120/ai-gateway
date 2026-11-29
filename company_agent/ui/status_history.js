/* Enhance WebUI's native status toggle without changing stored messages or jobs. */
(() => {
  if (window.companyStatusHistoryInstalled) return;
  window.companyStatusHistoryInstalled = true;

  const initialized = new WeakSet();
  const completionState = new WeakMap();
  const nativeLabels = new WeakMap();
  const pending = new Set();
  let scheduled = false;
  const text = node => (node?.textContent || '').replace(/\s+/g, ' ').trim();
  const plain = node => !node.querySelector('a, button, img, [role="button"]');

  function enhance(panel, {button, current}, completed) {
    panel.dataset.companyStatusHistory = '';
    panel.dataset.companyStatusCompleted = String(completed);
    button.classList.add('company-status-toggle');
    const label = button.contains(current) ? button : current.parentElement;
    label.classList.add('company-status-label');
    const first = !initialized.has(button);
    const finishing = completed && completionState.get(button) !== true;
    if (first) {
      initialized.add(button);
      nativeLabels.set(button, button.getAttribute('aria-label') || '展開/收合歷史狀態');
    }
    // Collapse once on completion; later clicks still belong to the user.
    if ((first || finishing) && button.getAttribute('aria-expanded') === 'true') button.click();
    completionState.set(button, completed);
    const expanded = button.getAttribute('aria-expanded') === 'true';
    panel.dataset.companyStatusExpanded = String(expanded);
    button.title = expanded ? '收合處理過程' : '點擊展開處理過程';
    button.setAttribute('aria-label', completed ? (expanded ? '收合處理過程' : '展開處理過程') : nativeLabels.get(button));
    current.setAttribute('aria-live', 'polite');
    current.setAttribute('aria-atomic', 'true');

    const history = [...panel.querySelectorAll('.status-description')]
      .filter(node => node !== current)
      .map(node => ({node, row: node.parentElement, value: text(node)}));
    let previous = null;
    for (const item of history) {
      delete item.row.dataset.companyStatusDuplicate;
      delete item.row.dataset.companyHistoryTail;
      if (plain(item.node) && item.value === previous) {
        item.row.dataset.companyStatusDuplicate = '';
      }
      previous = plain(item.node) ? item.value : null;
    }
    // The latest status remains above the history, so omit its repeated tail.
    for (let index = history.length - 1; !completed && index >= 0; index--) {
      const item = history[index];
      if (!plain(item.node) || !plain(current) || item.value !== text(current)) break;
      item.row.dataset.companyStatusDuplicate = '';
    }
    const visible = history.filter(item => !item.row.hasAttribute('data-company-status-duplicate'));
    visible.at(-1)?.row.setAttribute('data-company-history-tail', '');
    panel.dataset.companyHistoryEmpty = String(expanded && visible.length === 0);
  }

  function refresh(message) {
    if (!message.isConnected) return;
    const panels = new Map();
    for (const current of message.querySelectorAll('.status-description')) {
      if (current.closest('#response-content-container')) continue;
      const nestedButton = current.closest('button[aria-expanded]');
      // Newer WebUI builds place an overlay button beside the status label.
      const nativeLabel = current.parentElement;
      const header = nativeLabel.classList.contains('pointer-events-none') ? nativeLabel.parentElement : null;
      const button = nestedButton || header?.querySelector(':scope > button[aria-expanded]');
      const panel = nestedButton ? nestedButton.parentElement : header?.parentElement;
      if (button && panel?.classList.contains('flex-col') && message.contains(panel)) {
        panels.set(panel, {button, current});
      }
    }
    const ownedJob = message.querySelector('a[href^="/agents?job="]');
    const current = [...panels.values()].map(entry => entry.current);
    const completed = Boolean(ownedJob && current.length &&
      current.every(status => !status.querySelector('.shimmer')) &&
      text(message.querySelector('#response-content-container')));
    for (const [panel, entry] of panels) enhance(panel, entry, completed);

    // Old receipts contain the same pending status in both the native header and body.
    // Keep the work/cancel link, and reveal normal answer paragraphs after completion.
    for (const paragraph of message.querySelectorAll('[data-company-redundant-status]')) {
      delete paragraph.dataset.companyRedundantStatus;
    }
    const paragraphs = ownedJob ? [...message.querySelectorAll('#response-content-container p')] : [];
    window.companyWebSources?.refresh(message, paragraphs);
    if (!ownedJob) return;
    const latest = current.filter(status => status.querySelector('.shimmer'));
    // The terminal outcome is available in the process history; hide its entire
    // redundant body heading while keeping the result details and links.
    const result = paragraphs[0];
    if (completed && result && plain(result) && /^工作狀態\s*[:：]/.test(text(result))) {
      result.dataset.companyRedundantStatus = '';
    }
    // Omit the generated footer, retaining downloads embedded in the actual result.
    const footer = paragraphs.findIndex(paragraph =>
      text(paragraph) === '查看工作、下載與確認操作' &&
      paragraph.querySelector('a[href^="/agents?job="]'));
    if (completed && footer >= 0) {
      for (let index = footer; index < paragraphs.length; index++) {
        const paragraph = paragraphs[index];
        const links = paragraph.querySelectorAll('a');
        if (links.length !== 1 || text(paragraph) !== text(links[0]) ||
            (index > footer && !/^下載檔案\s+\d+$/.test(text(links[0])))) break;
        // Older replies sometimes contain their only downloads in this footer.
        if (index === footer || paragraphs.slice(0, footer).some(p =>
          [...p.querySelectorAll('a')].some(a => a.href === links[0].href)) ||
          [...message.querySelectorAll('#response-content-container li a')].some(a => a.href === links[0].href)) {
          paragraph.dataset.companyRedundantStatus = '';
        }
      }
    }
    const receipt = latest.length > 0 && paragraphs.length === 2 &&
      paragraphs[1].querySelector('a[href^="/agents?job="]') &&
      text(paragraphs[1]) === '查看工作或取消';
    for (const paragraph of paragraphs) {
      if (plain(paragraph) && ((receipt && paragraph === paragraphs[0]) ||
          latest.some(status => text(status) === text(paragraph)))) {
        paragraph.dataset.companyRedundantStatus = '';
      }
    }
  }

  function collect(node) {
    const element = node.nodeType === Node.ELEMENT_NODE ? node : node.parentElement;
    if (!element) return;
    const owner = element.closest('[id^="message-"]');
    if (owner) pending.add(owner);
    for (const message of element.querySelectorAll('[id^="message-"]')) pending.add(message);
  }

  function flush() {
    scheduled = false;
    const messages = [...pending];
    pending.clear();
    for (const message of messages) refresh(message);
  }

  const observer = new MutationObserver(records => {
    for (const record of records) {
      collect(record.target);
      for (const node of record.addedNodes) collect(node);
    }
    if (pending.size && !scheduled) {
      scheduled = true;
      requestAnimationFrame(flush);
    }
  });
  observer.observe(document.documentElement, {
    subtree: true, childList: true, characterData: true,
    attributes: true, attributeFilter: ['aria-expanded'],
  });
  collect(document.documentElement);
  flush();
})();
