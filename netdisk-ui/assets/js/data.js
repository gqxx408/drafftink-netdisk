/* 模拟数据 —— 校本网盘客户端原型。真实实现由 Rust 后端 API 提供 */
window.ND = (function () {
  const K = 1024, M = K * K;
  const f = (id, name, type, size, mtime, extra = {}) =>
    Object.assign({ id, name, type, size, mtime, owner: '郭老师', shared: false,
                    math: false, version: 1, cap: false, star: false }, extra);

  const root = [
    f('d1', '2026 秋季学期', 'folder', '-', '2 小时前'),
    f('d2', '数学教研组', 'folder', '-', '昨天'),
    f('d3', '考试归档', 'folder', '-', '3 天前', { shared: true }),
    f('d4', '教案模板', 'folder', '-', '12 月 2 日'),
    f('f1', '高三一模数学试卷.odt', 'odt', 2.1 * M, '12 月 10 日 14:30',
      { math: true, version: 3, shared: true, cap: true, source: 'item-export' }),
    f('f2', '一模成绩汇总.ods', 'ods', 486 * K, '12 月 10 日 15:02',
      { version: 2, cap: true }),
    f('f3', '试卷讲评课件.odp', 'odp', 3.4 * M, '12 月 10 日 16:20',
      { math: true, version: 1, source: 'item-export（规划）' }),
    f('f4', '学情分析报告（旧版）.pdf', 'pdf', 1.8 * M, '12 月 8 日',
      { source: 'export_semester_pdf' }),
    f('f5', '家长会通知.docx', 'docx', 86 * K, '12 月 7 日', { source: '存量待迁移' }),
    f('f6', '板书照片_12-06.jpg', 'img', 4.2 * M, '12 月 6 日', { source: 'camera' }),
    f('f7', '错题集锦（教研用）.ods', 'ods', 312 * K, '12 月 5 日',
      { math: true, version: 1, source: 'mistakes 规划' }),
    f('f8', '知识点达成率统计.xlsx', 'sheet', 240 * K, '12 月 3 日', { source: '存量待迁移' }),
  ];

  const folders = {
    d1: [
      f('d1a', '第一次月考', 'folder', '-', '10 月 12 日'),
      f('d1b', '期中', 'folder', '-', '11 月 8 日'),
      f('d1c', '一模', 'folder', '-', '12 月 10 日'),
      f('d1f1', '教学进度表.ods', 'ods', 92 * K, '9 月 1 日', { version: 4 }),
      f('d1f2', '学期成绩单.ods', 'ods', 620 * K, '今天 09:12', { math: false, cap: true }),
    ],
    d2: [
      f('d2f1', '集体备课记录.odt', 'odt', 180 * K, '12 月 9 日', { version: 3 }),
      f('d2f2', '公式资产清单.ods', 'ods', 128 * K, '12 月 9 日', { math: true }),
      f('d2f3', '单元卷（待定稿）.odt', 'odt', 1.1 * M, '12 月 6 日', { math: true }),
    ],
    d3: [
      f('d3f1', '2025 春季期末卷.odt', 'odt', 1.6 * M, '7 月 4 日', { math: true }),
      f('d3f2', '2025 春季成绩.ods', 'ods', 510 * K, '7 月 6 日'),
    ],
    d4: [ f('d4f1', '课时教案模板.odt', 'odt', 64 * K, '8 月 20 日') ],
  };

  const shares = [
    { id: 's1', name: '高三一模数学试卷.odt', audience: '高三（1）班 · 42 人', perm: '可查看',
      ttl: '7 天', jti: 'c7f3…a91d', state: '有效', source: 'IM 文件卡', math: true },
    { id: 's2', name: '一模成绩汇总.ods', audience: '数学教研组 · 8 人', perm: '可编辑',
      ttl: '30 天', jti: 'b204…77ce', state: '有效', source: '能力卡券', math: false },
    { id: 's3', name: '考试归档', audience: '教务处 · 3 人', perm: '可查看',
      ttl: '长期', jti: 'a8d1…0f32', state: '有效', source: '能力卡券', math: false },
    { id: 's4', name: '板书照片_12-06.jpg', audience: '高二（3）班', perm: '可查看',
      ttl: '1 天', jti: 'e551…9b40', state: '已撤销', source: '深链', math: false },
  ];

  const recent = [
    { date: '今天', items: [
      { id: 'r1', name: '高三一模数学试卷.odt', type: 'odt', who: '郭老师', time: '14:30', act: '编辑了 v3' },
      { id: 'r2', name: '一模成绩汇总.ods', type: 'ods', who: '郭老师', time: '15:02', act: '导出' },
      { id: 'r3', name: '试卷讲评课件.odp', type: 'odp', who: '系统', time: '16:20', act: '由试卷生成' },
    ]},
    { date: '昨天', items: [
      { id: 'r4', name: '集体备课记录.odt', type: 'odt', who: '李老师', time: '10:12', act: '编辑了 v3' },
      { id: 'r5', name: '公式资产清单.ods', type: 'ods', who: '郭老师', time: '17:44', act: '上传' },
    ]},
    { date: '12 月 8 日', items: [
      { id: 'r6', name: '学情分析报告（旧版）.pdf', type: 'pdf', who: '系统', time: '09:03', act: '导出' },
      { id: 'r7', name: '家长会通知.docx', type: 'docx', who: '王老师', time: '15:20', act: '共享给我' },
    ]},
  ];

  const trash = [
    { id: 't1', name: '草稿试卷_v0.odt', type: 'odt', size: 980 * K, del: '12 月 9 日', left: '29 天' },
    { id: 't2', name: '旧版成绩表.xlsx', type: 'sheet', size: 220 * K, del: '12 月 7 日', left: '27 天' },
    { id: 't3', name: '重复上传的照片.jpg', type: 'img', size: 3.8 * M, del: '12 月 3 日', left: '23 天' },
  ];

  const versions = [
    { v: 'v3', time: '2026-12-10 14:30', size: '2.1 MB', who: '郭老师', note: '补全第 17 题公式' },
    { v: 'v2', time: '2026-12-09 10:15', size: '2.0 MB', who: '李老师', note: '校对选择题选项' },
    { v: 'v1', time: '2026-12-08 09:00', size: '1.9 MB', who: '郭老师', note: '由组卷定稿导出' },
  ];

  const outbox = [
    { id: 'evt-000812', kind: 'paper.published', body: 'paper_id, commit, sid', from: 'sharing' },
    { id: 'evt-000813', kind: 'formula.exported', body: 'formula_id, hash', from: 'sharing' },
    { id: 'evt-000814', kind: 'file.uploaded', body: 'file_id, hash, version', from: 'netdisk' },
    { id: 'evt-000815', kind: 'grade.updated', body: 'student_id, paper_id', from: 'admin' },
  ];

  const fmtSize = (b) => b === '-' ? '—' :
    b >= M ? (b / M).toFixed(1) + ' MB' : (b / K).toFixed(0) + ' KB';

  return { root, folders, shares, recent, trash, versions, outbox, fmtSize };
})();
