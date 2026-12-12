/* 公共交互：外壳、右键菜单、Toast、卡券弹窗、上传队列、文件视图 */
(function () {
  const I = window.ND_ICON;
  const $ = (s, r = document) => r.querySelector(s);
  const $$ = (s, r = document) => Array.from(r.querySelectorAll(s));
  const D = () => window.ND;

  /* ---------- 注入全局浮层 ---------- */
  function injectOverlays() {
    document.body.insertAdjacentHTML('beforeend', `
      <div class="context-menu" id="ctxMenu"></div>
      <div class="toast-stack" id="toastStack"></div>
      <div class="modal-backdrop" id="modalBackdrop"><div class="modal" id="modalHost"></div></div>
      <div class="upload-flyout" id="uploadFlyout">
        <div class="uf-head">${I('upload')} 上传队列 <button class="icon-btn x" id="ufClose" style="width:26px;height:26px">${I('close')}</button></div>
        <div class="uf-list" id="ufList"></div>
        <div class="uf-foot"><button class="btn btn-sm btn-ghost" id="ufClear">清空已完成</button></div>
      </div>`);
  }

  /* ---------- Toast ---------- */
  window.ndToast = function (title, desc, tone = '') {
    const el = document.createElement('div');
    el.className = 'toast ' + tone;
    el.innerHTML = `<div style="flex:1"><div class="t">${title}</div>${desc ? `<div class="d">${desc}</div>` : ''}</div>
                    <button class="close icon-btn" style="width:22px;height:22px">${I('close')}</button>`;
    el.querySelector('.close').onclick = () => el.remove();
    $('#toastStack').appendChild(el);
    setTimeout(() => el.remove(), 4200);
  };

  /* ---------- 模态 ---------- */
  window.ndModal = function (html) {
    $('#modalHost').innerHTML = html;
    $('#modalBackdrop').classList.add('show');
  };
  window.ndCloseModal = () => $('#modalBackdrop').classList.remove('show');

  /* ---------- 右键菜单 ---------- */
  const MENU = [
    { icon: 'download', label: '下载' },
    { icon: 'eye', label: '预览 / 详情' },
    { icon: 'share', label: '分享（能力卡券）' },
    { icon: 'edit', label: '重命名' },
    { icon: 'move', label: '移动到…' },
    { divider: true },
    { icon: 'send', label: '发送到作业', tail: 'homework' },
    { icon: 'board', label: '插入到白板', tail: 'drn' },
    { icon: 'slides', label: '作为试卷讲评', tail: 'sharing' },
    { divider: true },
    { icon: 'trash', label: '移到回收站', danger: true },
  ];
  function buildMenu() {
    return MENU.map(m => m.divider ? '<div class="divider"></div>' :
      `<button data-act="${m.label}" class="${m.danger ? 'danger' : ''}">${I(m.icon)} ${m.label}
        ${m.tail ? `<span class="tail" style="margin-left:auto;font-size:10px;color:var(--text-faint)">${m.tail}</span>` : ''}</button>`).join('')
      + '<div class="hint">深链 · drafftink:// 协议</div>';
  }
  function bindContextMenu(getId) {
    const menu = $('#ctxMenu');
    menu.innerHTML = buildMenu();
    document.addEventListener('contextmenu', (e) => {
      const row = e.target.closest('[data-file-id]');
      if (!row || !$('#filePane')) return;
      e.preventDefault();
      window.__ctxId = row.dataset.fileId;
      window.__ctxName = row.dataset.name || '选中文件';
      menu.style.left = Math.min(e.clientX, innerWidth - 230) + 'px';
      menu.style.top = Math.min(e.clientY, innerHeight - 380) + 'px';
      menu.classList.add('show');
    });
    document.addEventListener('click', () => menu.classList.remove('show'));
    menu.addEventListener('click', (e) => {
      const b = e.target.closest('button'); if (!b) return;
      menu.classList.remove('show');
      handleAction(b.dataset.act, window.__ctxName);
    });
  }
  function handleAction(act, name) {
    name = name || '选中文件';
    if (act.includes('分享')) return openShareModal(name);
    if (act.includes('预览')) { location.href = 'preview.html'; return; }
    if (act.includes('回收站')) { ndToast('已移到回收站', name + ' · 30 天后自动清理', 'warn'); return; }
    if (act.includes('发送到作业')) { ndToast('深链已唤起', 'drafftink://homework/assign?file=…', 'ok'); return; }
    if (act.includes('插入到白板')) { ndToast('深链已唤起', 'drafftink://notes/import?ticket=…', 'ok'); return; }
    if (act.includes('试卷讲评')) { ndToast('已提交讲评生成', '每题一页 · 公式走 MathML', 'ok'); return; }
    ndToast(act, name, 'ok');
  }
  window.ndHandleAction = handleAction;

  /* ---------- 分享卡券弹窗 ---------- */
  window.ndOpenShare = openShareModal;
  function openShareModal(name) {
    name = name || '高三一模数学试卷.odt';
    ndModal(`
      <div class="modal-head">${I('key')}<h3>分享「${name}」</h3>
        <button class="icon-btn x" onclick="ndCloseModal()" style="margin-left:auto">${I('close')}</button></div>
      <div class="modal-body">
        <div class="note blue">${I('shield')}<div>分享走 <b>drafftink-id</b> 签发的能力卡券：短时 JWT、限定受众、带 <span class="inline-code">jti</span> 可撤销；不暴露业务数据库。</div></div>
        <div class="field"><label>受众</label>
          <div class="control"><select id="shAud"><option>高三（1）班 · 42 人</option><option>数学教研组 · 8 人</option><option>指定教师 / 学生</option></select></div>
          <div class="chip-row"><span class="chip">高三（1）班 ${I('close')}</span><span class="chip">李老师 ${I('close')}</span></div>
        </div>
        <div class="field"><label>权限与有效期</label>
          <div class="control"><select id="shPerm"><option>可查看</option><option>可编辑</option></select>
            <select id="shTtl"><option>7 天</option><option>1 天</option><option>30 天</option></select></div></div>
        <div id="shResult" style="display:none">
          <div class="section-title">${I('link')} 已生成</div>
          <div class="code-box">drafftink://drive/open?file=f1&amp;cap=eyJhbGciOiJSUzI1NiIs…<br>jti=c7f3a91d · aud=netdisk · exp=7d</div>
        </div>
      </div>
      <div class="modal-foot">
        <button class="btn" onclick="ndCloseModal()">取消</button>
        <button class="btn btn-primary" id="shCreate">${I('key')} 签发卡券</button>
      </div>`);
    $('#shCreate').onclick = () => {
      $('#shResult').style.display = 'block';
      $('#shCreate').innerHTML = I('copy') + ' 复制链接';
      $('#shCreate').onclick = () => { ndToast('链接已复制', '可粘贴到 IM 生成文件卡', 'ok'); ndCloseModal(); };
      ndToast('卡券已签发', 'RS256 · JWKS 可验签 · jti 可撤销', 'ok');
    };
  }

  /* ---------- 上传队列 ---------- */
  let uploads = [
    { name: '高三一模数学试卷.odt', size: '2.1 MB', p: 100 },
    { name: '一模成绩汇总.ods', size: '486 KB', p: 100 },
  ];
  function renderUploads() {
    const box = $('#ufList');
    box.innerHTML = uploads.map((u, i) => `
      <div class="uf-item">${I('file')}<div class="meta">
        <div class="fn">${u.name}</div>
        <div class="progress"><i style="width:${u.p}%"></i></div>
        <div class="sub">${u.size} · ${u.p === 100 ? '已完成' : u.p + '%'}</div>
      </div>${u.p === 100 ? `<span style="color:var(--success)">${I('check')}</span>` : ''}</div>`).join('') || '<div class="empty-detail">队列为空</div>';
    const active = uploads.filter(u => u.p < 100).length;
    const sb = $('#sbTrans');
    if (sb) sb.innerHTML = active ? `${I('sync')} ${active} 个文件上传中 · 2.4 MB/s` : `${I('check')} 传输队列空闲`;
    const bar = $('#sbBar'); if (bar) bar.style.width = (active ? 68 : 0) + '%';
  }
  let timer = null;
  function addUpload(name, size) {
    uploads.push({ name, size: size || '1.6 MB', p: 0 });
    $('#uploadFlyout').classList.add('show');
    renderUploads();
    if (timer) return;
    timer = setInterval(() => {
      let changed = false;
      uploads.forEach(u => { if (u.p < 100) { u.p = Math.min(100, u.p + 14 + Math.random() * 20); changed = true; } });
      renderUploads();
      if (!changed || uploads.every(u => u.p === 100)) { clearInterval(timer); timer = null;
        ndToast('上传完成', '已生成 SHA256SUMS 校验条目', 'ok'); }
    }, 420);
  }
  window.ndAddUpload = addUpload;
  function bindUpload() {
    renderUploads();
    $('#sbUpload').onclick = () => $('#uploadFlyout').classList.toggle('show');
    $('#ufClose').onclick = () => $('#uploadFlyout').classList.remove('show');
    $('#ufClear').onclick = () => { uploads = uploads.filter(u => u.p < 100); renderUploads(); };
    $$('[data-upload]').forEach(b => b.onclick = () => addUpload(b.dataset.upload || '新建文档.odt', '1.4 MB'));
    const pane = $('#filePane'), ov = $('#dropOverlay');
    if (pane && ov) {
      pane.addEventListener('dragover', e => { e.preventDefault(); ov.classList.add('show'); });
      pane.addEventListener('dragleave', e => { if (!pane.contains(e.relatedTarget)) ov.classList.remove('show'); });
      pane.addEventListener('drop', e => {
        e.preventDefault(); ov.classList.remove('show');
        const fs = e.dataTransfer.files;
        if (fs.length) Array.from(fs).forEach(x => addUpload(x.name, D().fmtSize(x.size)));
        else addUpload('拖入的试卷.odt', '1.9 MB');
      });
    }
  }

  /* ---------- 文件视图（index） ---------- */
  let view = 'list', cwd = 'root', sel = new Set();
  function currentList() { return cwd === 'root' ? D().root : (D().folders[cwd] || []); }
  function iconFor(t) {
    const map = { folder: 'folder', odt: 'doc', ods: 'sheet', odp: 'slides', sheet: 'sheet',
                  pdf: 'pdf', docx: 'doc', img: 'image' };
    return I(map[t] || 'file');
  }
  function badgeSet(x) {
    let h = '';
    if (x.math) h += '<span class="badge math">MathML</span>';
    if (x.cap) h += '<span class="badge cap">卡券</span>';
    if (x.shared) h += '<span class="badge gray">已共享</span>';
    return h;
  }
  function renderFiles() {
    const list = currentList();
    const wrap = $('#fileTableWrap'); if (!wrap) return;
    const q = ($('#globalSearch')?.value || '').trim().toLowerCase();
    const shown = list.filter(x => !q || x.name.toLowerCase().includes(q));
    if (view === 'list') {
      wrap.innerHTML = `<table class="file-table"><thead><tr>
        <th style="width:28px"><input type="checkbox" class="cb" id="selAll"></th>
        <th>名称</th><th style="width:100px">大小</th><th style="width:150px">修改时间</th>
        <th style="width:120px">标记</th><th style="width:90px"></th></tr></thead><tbody>
        ${shown.map(x => `<tr data-file-id="${x.id}" data-name="${x.name}" class="${sel.has(x.id) ? 'sel' : ''}">
          <td><input type="checkbox" class="cb row-cb" ${sel.has(x.id) ? 'checked' : ''}></td>
          <td class="name-cell"><div class="name-wrap">
            <span class="file-ico ${x.type}">${iconFor(x.type)}</span>
            <div style="min-width:0"><div class="file-name">${x.type === 'folder'
              ? `<a href="#" data-open="${x.id}">${x.name}</a>` : `<a href="preview.html">${x.name}</a>`}</div>
              <div class="sub">${x.owner} · ${x.source || (x.version > 1 ? 'v' + x.version : '')}</div></div>
          </div></td>
          <td>${D().fmtSize(x.size)}</td><td>${x.mtime}</td>
          <td><div class="chip-row">${badgeSet(x)}</div></td>
          <td><div class="row-actions">
            <button class="mini-btn" data-act="分享（能力卡券）" title="分享">${I('share')}</button>
            <button class="mini-btn" data-act="预览 / 详情" title="详情">${I('eye')}</button>
            <button class="mini-btn" data-act="more" title="更多">${I('dots')}</button>
          </div></td></tr>`).join('')}
        </tbody></table>`;
    } else {
      wrap.innerHTML = `<div class="file-grid">${shown.map(x => `
        <div class="file-card ${sel.has(x.id) ? 'sel' : ''}" data-file-id="${x.id}" data-name="${x.name}">
          <div class="file-ico ${x.type}">${iconFor(x.type)}</div>
          <span class="file-name">${x.name}</span><span class="sub">${D().fmtSize(x.size)} · ${x.mtime}</span>
          <div class="badges">${badgeSet(x)}</div></div>`).join('')}</div>`;
    }
    bindRows();
    renderDetail();
  }
  function bindRows() {
    $$('[data-file-id]').forEach(el => {
      el.addEventListener('click', (e) => {
        if (e.target.closest('.row-actions') || e.target.classList.contains('cb')) return;
        const id = el.dataset.fileId;
        if (e.target.closest('[data-open]')) { e.preventDefault();
          cwd = id; sel.clear(); $('#bcCurrent').textContent = el.dataset.name;
          $('#bcFolder').style.display = 'flex'; renderFiles(); return; }
        if (e.ctrlKey || e.metaKey) { sel.has(id) ? sel.delete(id) : sel.add(id); }
        else { sel = new Set([id]); }
        renderFiles();
      });
    });
    $$('.row-cb').forEach(cb => cb.onchange = () => {
      const id = cb.closest('[data-file-id]').dataset.fileId;
      cb.checked ? sel.add(id) : sel.delete(id); renderFiles();
    });
    $$('[data-act]').forEach(b => b.onclick = (e) => {
      e.stopPropagation();
      const row = b.closest('[data-file-id]');
      if (b.dataset.act === 'more') {
        const r = b.getBoundingClientRect(), m = $('#ctxMenu');
        window.__ctxName = row?.dataset.name || '选中文件';
        m.style.left = Math.min(r.left, innerWidth - 230) + 'px';
        m.style.top = (r.bottom + 4) + 'px'; m.classList.add('show');
      } else handleAction(b.dataset.act, row?.dataset.name);
    });
    const all = $('#selAll');
    if (all) all.onchange = () => { sel = all.checked ? new Set(currentList().map(x => x.id)) : new Set(); renderFiles(); };
  }
  function renderDetail() {
    const pane = $('#detailPane'); if (!pane) return;
    const bar = $('#selectionBar');
    if (bar) { bar.classList.toggle('show', sel.size > 0); if (sel.size) $('#selCount').textContent = sel.size; }
    const item = currentList().find(x => sel.has(x.id));
    if (!item) { pane.innerHTML = `<div class="empty-detail">${I('file', 'xl')}<div style="margin-top:10px">选择文件查看详情</div>
      <div style="margin-top:6px;font-size:11px">右键可唤起深链与卡券操作</div></div>`; return; }
    pane.innerHTML = `
      <div class="detail-head"><span class="file-ico ${item.type}">${iconFor(item.type)}</span>
        <div style="min-width:0"><h3>${item.name}</h3><div class="sub">${item.owner} · ${item.mtime}</div></div></div>
      <div class="detail-sec"><h4>属性</h4>
        <div class="kv"><span>大小</span><span>${D().fmtSize(item.size)}</span></div>
        <div class="kv"><span>格式</span><span>${item.type.toUpperCase()}</span></div>
        <div class="kv"><span>版本</span><span>v${item.version}</span></div>
        <div class="kv"><span>来源</span><span>${item.source || '本地上传'}</span></div>
        <div class="kv"><span>MathML</span><span>${item.math ? '已写入 content.xml' : '无'}</span></div>
        <div class="chip-row" style="margin-top:9px">${badgeSet(item) || '<span class="badge">未共享</span>'}</div></div>
      <div class="detail-sec"><h4>操作</h4><div class="action-list">
        <button data-dact="预览 / 详情">${I('eye')} 预览 / 详情</button>
        <button data-dact="分享（能力卡券）">${I('key')} 分享（能力卡券）</button>
        <button data-dact="发送到作业">${I('send')} 发送到作业 <span class="tail">深链</span></button>
        <button data-dact="插入到白板">${I('board')} 插入到白板 <span class="tail">深链</span></button>
        <button data-dact="作为试卷讲评">${I('slides')} 作为试卷讲评 <span class="tail">深链</span></button>
        <button data-dact="下载">${I('download')} 下载</button>
      </div></div>
      <div class="detail-sec"><h4>归档边界</h4>
        <div class="note">${I('warn')}<div>产品导出的 ODF 直接归档，<b>不得经过 LibreOffice 重存</b>——重存会丢失 MathML 公式。</div></div></div>`;
    $$('[data-dact]', pane).forEach(b => b.onclick = () => handleAction(b.dataset.dact, item.name));
  }
  function bindFilesPage() {
    if (!$('#filePane')) return;
    $('#btnViewList').onclick = () => { view = 'list'; $('#btnViewList').classList.add('on'); $('#btnViewGrid').classList.remove('on'); renderFiles(); };
    $('#btnViewGrid').onclick = () => { view = 'grid'; $('#btnViewGrid').classList.add('on'); $('#btnViewList').classList.remove('on'); renderFiles(); };
    $('#btnDetailToggle').onclick = () => $('#detailPane').classList.toggle('hidden');
    $('#bcHome').onclick = (e) => { e.preventDefault(); cwd = 'root'; sel.clear();
      $('#bcFolder').style.display = 'none'; renderFiles(); };
    $('#btnNew').onclick = () => ndToast('新建', '文件夹 / ODT 文档 / ODS 表格', 'ok');
    $('#selClear').onclick = () => { sel.clear(); renderFiles(); };
    $('#selShare').onclick = () => openShareModal();
    bindContextMenu();
    renderFiles();
  }

  /* ---------- 其它页面 ---------- */
  function bindShared() {
    const body = $('#shareBody'); if (!body) return;
    let tab = 'mine';
    const draw = () => {
      const rows = D().shares.filter(s => tab === 'mine' ? true : s.source === '深链' || s.source === 'IM 文件卡');
      body.innerHTML = `<table class="table-wide"><thead><tr><th>名称</th><th>受众</th><th>权限</th>
        <th>有效期</th><th>jti</th><th>状态</th><th></th></tr></thead><tbody>
        ${rows.map(s => `<tr><td style="color:var(--text)">${I(s.math ? 'doc' : 'file')} ${s.name}
            ${s.math ? '<span class="badge math">MathML</span>' : ''}</td>
          <td>${s.audience}</td><td>${s.perm}</td><td>${s.ttl}</td>
          <td class="mono">${s.jti}</td>
          <td><span class="badge ${s.state === '有效' ? 'ok' : 'gray'}">${s.state}</span></td>
          <td><button class="mini-btn" title="撤销" data-revoke="${s.name}">${I('close')}</button></td></tr>`).join('')}
        </tbody></table>`;
      $$('[data-revoke]').forEach(b => b.onclick = () => ndToast('卡券已撤销', b.dataset.revoke + ' · jti 加入撤销列表', 'warn'));
    };
    $$('#shareTabs button').forEach(b => b.onclick = () => {
      $$('#shareTabs button').forEach(x => x.classList.remove('btn-primary'));
      b.classList.add('btn-primary'); tab = b.dataset.tab; draw();
    });
    draw();
  }
  function bindRecent() {
    const body = $('#recentBody'); if (!body) return;
    body.innerHTML = D().recent.map(g => `<div class="timeline-group">
      <div class="timeline-date">${g.date}</div>
      ${g.items.map(x => `<div class="timeline-item"><span class="file-ico ${x.type}">${iconFor(x.type)}</span>
        <div><div style="color:var(--text)">${x.name}</div><div class="sub">${x.who} · ${x.act}</div></div>
        <span class="time">${x.time}</span></div>`).join('')}</div>`).join('');
  }
  function bindTrash() {
    const body = $('#trashBody'); if (!body) return;
    body.innerHTML = `<table class="table-wide"><thead><tr><th>名称</th><th>大小</th><th>删除时间</th>
      <th>剩余保留</th><th></th></tr></thead><tbody>
      ${D().trash.map(x => `<tr><td style="color:var(--text)">${I('file')} ${x.name}</td>
        <td>${D().fmtSize(x.size)}</td><td>${x.del}</td><td>${x.left}</td>
        <td><button class="btn btn-sm" data-restore="${x.name}">恢复</button>
            <button class="btn btn-sm btn-danger" data-purge="${x.name}">永久删除</button></td></tr>`).join('')}
      </tbody></table>`;
    $$('[data-restore]').forEach(b => b.onclick = () => ndToast('已恢复', b.dataset.restore, 'ok'));
    $$('[data-purge]').forEach(b => b.onclick = () => ndToast('已永久删除', b.dataset.purge, 'err'));
  }
  function bindActivity() {
    const body = $('#outboxBody'); if (!body) return;
    body.innerHTML = `<table class="table-wide"><thead><tr><th>event_id</th><th>kind</th><th>正文（仅 ID / 哈希 / 版本）</th>
      <th>生产方</th></tr></thead><tbody>
      ${D().outbox.map(e => `<tr><td class="mono">${e.id}</td><td><span class="badge cap">${e.kind}</span></td>
        <td class="mono">${e.body}</td><td>${e.from}</td></tr>`).join('')}</tbody></table>`;
    $$('[data-sim]').forEach(b => b.onclick = () => {
      if (b.dataset.sim === 'upload') return addUpload('课堂随堂练习.odt', '1.2 MB');
      ndToast('模拟事件已入 outbox', '按 event_id 幂等 · 等待跨产品订阅', 'ok');
    });
  }
  function bindPreview() {
    $$('[data-pv-share]').forEach(b => b.onclick = () => openShareModal());
    $$('[data-pv-act]').forEach(b => b.onclick = () => handleAction(b.dataset.pvAct, '高三一模数学试卷.odt'));
    $$('.thumb').forEach(t => t.onclick = () => { $$('.thumb').forEach(x => x.classList.remove('on')); t.classList.add('on'); });
  }
  function bindShell() {
    const page = document.body.dataset.page;
    $$('[data-nav]').forEach(a => a.classList.toggle('active', a.dataset.nav === page));
    const s = $('#globalSearch');
    if (s) s.addEventListener('input', () => { if ($('#filePane')) renderFiles(); });
    $('#modalBackdrop').addEventListener('click', e => { if (e.target.id === 'modalBackdrop') ndCloseModal(); });
    document.addEventListener('keydown', e => { if (e.key === 'Escape') { ndCloseModal(); $('#ctxMenu').classList.remove('show'); } });
    bindUpload();
  }

  document.addEventListener('DOMContentLoaded', () => {
    injectOverlays(); bindShell();
    bindFilesPage(); bindShared(); bindRecent(); bindTrash(); bindActivity(); bindPreview();
  });
})();
