/* Preview the saved Company Agent source footer in the chat. */
(() => {
  if (window.companyWebSources) return;
  const panels = new WeakMap();

  function element(tag, className, text) {
    const node = document.createElement(tag);
    node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
  }

  function standaloneLink(paragraph) {
    const links = paragraph.querySelectorAll('a[href]');
    return links.length === 1 && paragraph.textContent.trim() === links[0].textContent.trim() ? links[0] : null;
  }

  function sourceUrl(href) {
    try {
      const url = new URL(href);
      if (['https:', 'http:'].includes(url.protocol) && !url.username && !url.password) return url;
    } catch {
      // Relative and malformed links never become source preview links.
    }
    return null;
  }

  function decoded(value) {
    try { return decodeURI(value); } catch { return value; }
  }

  function footer(paragraphs) {
    const start = paragraphs.findIndex(paragraph => {
      const link = standaloneLink(paragraph);
      return link?.textContent.trim() === '查看工作、下載與確認操作' &&
        link.getAttribute('href').startsWith('/agents?job=');
    });
    if (start < 0) return null;
    const job = new URL(standaloneLink(paragraphs[start]).href).searchParams.get('job');
    if (!job || !/^[a-z0-9_-]{1,128}$/i.test(job)) return null;
    const entries = [];
    for (const paragraph of paragraphs.slice(start + 1)) {
      const link = standaloneLink(paragraph);
      const title = link?.textContent.trim();
      if (!entries.length && /^下載檔案 \d+$/.test(title || '')) continue;
      if (title !== `網路來源 ${entries.length + 1}`) break;
      const url = sourceUrl(link.getAttribute('href'));
      if (!url) break;
      entries.push({paragraph, url});
    }
    return entries.length ? {job, entries} : null;
  }

  function card(url) {
    const anchor = element('a', 'company-web-source');
    anchor.href = url.href;
    anchor.target = '_blank';
    anchor.rel = 'noopener noreferrer';
    const fallback = url.pathname === '/' ? url.hostname : decoded(url.pathname);
    const title = element('span', 'company-web-source-title', fallback);
    const site = element('span', 'company-web-source-site', url.hostname);
    site.hidden = fallback === url.hostname;
    const preview = element('span', 'company-web-source-preview');
    preview.hidden = true;
    anchor.append(title, site, preview);
    return {anchor, title, site, preview, url};
  }

  function fill(cards, sources) {
    if (!Array.isArray(sources)) return;
    const byUrl = new Map();
    for (const source of sources) {
      const url = typeof source?.url === 'string' && sourceUrl(source.url);
      if (url) byUrl.set(url.href, source);
    }
    for (const {title, site, preview, url} of cards) {
      const source = byUrl.get(url.href);
      if (!source) continue;
      if (typeof source.title === 'string' && source.title.trim() && source.title !== source.url) {
        title.textContent = source.title;
      }
      const kind = {search_snippet: '搜尋摘要', page_extract: '網頁摘錄'}[source.kind];
      if (kind) site.textContent = `${url.hostname} · ${kind}`;
      site.hidden = title.textContent === site.textContent;
      if (typeof source.preview === 'string' && source.preview.trim()) {
        preview.textContent = source.preview;
        preview.hidden = false;
      }
    }
  }

  function clear(state) {
    if (!state) return;
    state.panel.remove();
    for (const {paragraph} of state.entries) delete paragraph.dataset.companySourceLink;
  }

  function refresh(message, paragraphs) {
    const previous = panels.get(message);
    const current = footer(paragraphs);
    if (!current) {
      clear(previous);
      panels.delete(message);
      return;
    }
    const sameJob = previous?.job === current.job;
    if (sameJob && previous.panel.isConnected && previous.entries.length === current.entries.length &&
        current.entries.every(({paragraph, url}, index) => paragraph === previous.entries[index].paragraph &&
          url.href === previous.entries[index].url.href)) return;
    const open = sameJob && previous.panel.open;
    clear(previous);

    const panel = element('details', 'company-web-sources');
    const list = element('div', 'company-web-sources-list');
    const cards = current.entries.map(({url}) => card(url));
    panel.append(element('summary', 'company-web-sources-toggle', `網路來源（${cards.length}）`), list);
    list.append(...cards.map(({anchor}) => anchor));
    const state = {...current, panel, request: sameJob ? previous.request : null};
    panels.set(message, state);
    panel.addEventListener('toggle', async () => {
      if (!panel.open) return;
      try {
        state.request ??= fetch(`/agents/jobs/${encodeURIComponent(state.job)}/web-sources`, {
          credentials: 'same-origin', cache: 'no-store',
        }).then(async response => {
          if (!response.ok) throw new Error('Source previews unavailable');
          return (await response.json()).sources;
        });
        const sources = await state.request;
        if (panels.get(message) === state) fill(cards, sources);
      } catch {
        state.request = null;
      }
    });
    current.entries[0].paragraph.before(panel);
    for (const {paragraph} of current.entries) paragraph.dataset.companySourceLink = '';
    panel.open = open;
  }

  window.companyWebSources = {refresh};
})();
