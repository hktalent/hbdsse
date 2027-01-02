/* pii-graph 前端主脚本（原 index.html 内联脚本抽出，便于浏览器 / CDN 长期缓存）
   依赖：window.PII_I18N（web/i18n/*.js）、window.REGION（region.js）、footer.js。
   修改本文件后请同步递增 index.html 中的 ?v= 版本号。 */
const KIND = {
  name:    {color:'#4f9dff'},
  phone:   {color:'#33c48d'},
  idcard:  {color:'#f0a23b'},
  address: {color:'#b07cff'},
  postal:  {color:'#8892a6'},
  agent:   {color:'#ff6b8b'},
};

/* ===== 多语言：文案在 web/i18n/<code>.js 独立语言包里，按 window.PII_I18N 注册 =====
   扩语言只要新增一个语言包并在 index.html 里加一行 <script src="./i18n/<code>.js">。
   LANG 存 localStorage(pii.lang)，applyI18n() 负责刷新静态文案与依赖语言的动态块。 */
const LANG_KEY = 'pii.lang';
const I18N = window.PII_I18N || {};
const LANG_CODES = Object.keys(I18N);
const DEFAULT_LANG = LANG_CODES.indexOf('zh') >= 0 ? 'zh' : (LANG_CODES[0] || 'zh');
let LANG = DEFAULT_LANG;

function langPack(code){
  return I18N[code] || I18N[DEFAULT_LANG] || { code: code || 'zh', messages: {}, kinds: {} };
}
function t(k, vars){
  const cur = langPack(LANG), base = langPack(DEFAULT_LANG);
  let s = cur.messages && cur.messages[k] != null ? cur.messages[k]
        : (base.messages && base.messages[k] != null ? base.messages[k] : k);
  if (vars) s = String(s).replace(/\{(\w+)\}/g, (_, n) => vars[n] != null ? vars[n] : '{' + n + '}');
  return s;
}
function kindLabel(k){ const ks = langPack(LANG).kinds || {}; return ks[k] || k; }
function nextLangCode(){
  if (!LANG_CODES.length) return LANG;
  const i = LANG_CODES.indexOf(LANG);
  return LANG_CODES[(i + 1) % LANG_CODES.length] || LANG;
}
function nextLangPack(){ return langPack(nextLangCode()); }
function loadLang(){
  let v = '';
  try{ v = localStorage.getItem(LANG_KEY) || ''; }catch(e){}
  LANG = I18N[v] ? v : DEFAULT_LANG;
}
function setLang(l){
  LANG = I18N[l] ? l : DEFAULT_LANG;
  try{ localStorage.setItem(LANG_KEY, LANG); }catch(e){}
  applyI18n();
}
function cycleLang(){ setLang(nextLangCode()); }
function applyI18n(){
  document.documentElement.lang = langPack(LANG).htmlLang || LANG;
  const S = (sel, txt) => { const el = document.querySelector(sel); if (el) el.textContent = txt; };
  const H = (sel, html) => { const el = document.querySelector(sel); if (el) el.innerHTML = html; };
  const T = (sel, title) => { const el = document.querySelector(sel); if (el) el.title = title; };
  S('#go', t('go')); S('#fit .tx', t('fit'));
  S('#tglLeft .tx', t('left')); S('#tglRight .tx', t('right'));
  S('#kindsLabel', t('kinds')); S('#filterLabel', t('filter'));
  S('#infoLabel', t('info.title')); T('#navBtn', t('t.menu'));
  T('#chatBtn', '聊天 / chat');
  T('#filterBtn', t('t.filter')); T('#kindsBtn', t('t.kinds'));
  T('#mode3d', t('t.mode3d')); T('#tglLeft', t('t.left')); T('#tglRight', t('t.right'));
  T('#fit', t('fit.title'));
  T('#iBtn', t('t.info'));
  S('#ccTitle', t('calls.title'));
  const ccx = document.getElementById('ccX'); if (ccx) ccx.title = t('calls.closeTitle');
  // 扫码界面
  const sb = document.getElementById('scanBtn');
  if (sb){ sb.title = t('scan.title'); sb.setAttribute('aria-label', t('scan.title')); }
  S('#scanTitle', t('scan.title'));
  S('#scanPick', t('scan.pick'));
  const sx = document.getElementById('scanX'); if (sx) sx.title = t('scan.close');
  document.querySelectorAll('.scan-modes button').forEach(b => {
    b.textContent = b.dataset.mode === 'text' ? t('scan.modeText') : t('scan.modeCode');
  });
  // 提示语只在"没在扫"/"还是初始提示"时跟着语言变，别覆盖正在显示的识别结果
  const sm = document.getElementById('scanMsg');
  if (sm && (!sm.textContent || sm.textContent === (SCAN.said || '') )){
    if (!SCAN.open || !SCAN.said) sm.textContent = SCAN.mode === 'text' ? t('scan.textHint') : t('scan.hint');
  }
  const cct = document.getElementById('ccTgl'); if (cct) cct.title = t('calls.tglTitle');
  const ccn = document.getElementById('ccNote'); if (ccn) ccn.textContent = t('calls.note');
  const _st = document.getElementById('ccStale'); if (_st) _st.textContent = t('calls.cached');
  // 卡片文案都靠 JS 渲染，切语言后重画一遍（有数据才重画）
  if (typeof CALLS !== 'undefined' && CALLS.got && CALLS.sig) CALLS.sig = '';
  const np = nextLangPack();
  const lb = document.getElementById('langBtn'); if (lb){ lb.textContent = np.short || np.name || np.code; lb.title = t('t.lang'); }
  const q = document.getElementById('q'); if (q) q.placeholder = t('q.placeholder');
  S('#leftHitsSec', t('sec.hits')); S('#leftLegendSec', t('sec.legend'));
  S('#leftHowSec', t('sec.how')); S('#rightSec', t('sec.detail'));
  H('#howText', t('how'));
  S('#filterTitle', t('filter.title')); S('#sexLab', t('sex')); S('#ageLab', t('age')); S('#regLab', t('region'));
  document.querySelectorAll('#sexChips button').forEach(b=>{
    const s = b.dataset.sex;
    b.textContent = s === 'male' ? t('male') : (s === 'female' ? t('female') : t('any'));
  });
  const ageChk = document.getElementById('ageOn');
  if (ageChk) ageChk.title = t('t.ageOn');
  const mi = document.getElementById('minAge');
  if (mi){ mi.placeholder = t('age.minPh'); mi.title = t('t.minAge'); }
  const ma = document.getElementById('maxAge');
  if (ma){ ma.placeholder = t('age.maxPh'); ma.title = t('t.maxAge'); }
  const rg = document.getElementById('regFilter');
  if (rg){ rg.placeholder = t('region.ph'); rg.title = t('t.region'); }
  S('#filterReset', t('reset'));
  H('#filterNote', t('filter.note'));
  S('#kindsTitle', t('kinds.title')); H('#kindsNote', t('kinds.note'));
  S('#infoTitle', t('info.title'));
  const st = document.getElementById('stats');
  if (st && (!st.textContent.trim() || /^(加载中…|Loading…)$/.test(st.textContent.trim())))
    st.textContent = t('info.loading');
  // 空状态占位文案
  if (!state.nodes.size){
    H('#hits', '<div style="color:var(--dim)">' + t('hits.empty') + '</div>');
    H('#detail', '<div style="color:var(--dim)">' + t('detail.empty') + '</div>');
  } else if (!state.selected){
    H('#detail', '<div style="color:var(--dim)">' + t('detail.empty') + '</div>');
  }
  // 提示区也随语言和角色刷新（管理员显示引导，受限账号显示授权提示）
  const hEl = document.getElementById('hint');
  if (hEl) hEl.innerHTML = (ME && ME.role !== 'admin') ? t('admin.hintRestricted') : t('hint.initial');
  // 已经选中节点时：切换语言后把详情和命中重画成当前语言
  if (state.selected){ try{ loadDetail(state.selected); }catch(e){} }
  if (state.seedId && state.nodes.get(state.seedId)){ try{ renderHits(state.nodes.get(state.seedId)); }catch(e){} }
  S('#lgTitle', t('lg.title')); S('#lgSub', t('lg.sub')); S('#lgUserLab', t('lg.user'));
  S('#lgPassLab', t('lg.pass')); S('#lgBtn', t('lg.btn'));
  const ll = document.getElementById('lgLang'); if (ll) ll.textContent = np.name || np.code;

  // 管理员弹窗（静态部分：标题 / 占位 / 按钮 / 规则）
  S('#usersTitle', t('users.title')); T('#usersClose', t('users.close'));
  const nuName = document.getElementById('nuName'); if (nuName) nuName.placeholder = t('users.namePh');
  const nuPass = document.getElementById('nuPass'); if (nuPass) nuPass.placeholder = t('users.passPh');
  const nuAllow = document.getElementById('nuAllow'); if (nuAllow) nuAllow.placeholder = t('users.allowPh');
  S('#addUserBtn', t('users.add'));
  S('#secTitle', t('sec.title')); T('#secClose', t('users.close'));
  const sbIp = document.getElementById('sbIp'); if (sbIp) sbIp.placeholder = t('sec.ipPh');
  const sbDays = document.getElementById('sbDays'); if (sbDays) sbDays.title = t('sec.daysTitle');
  const sbReason = document.getElementById('sbReason'); if (sbReason) sbReason.placeholder = t('sec.reasonPh');
  S('#secBlockBtn', t('sec.block'));
  H('#secRules', t('sec.rules'));
  const _sy = document.getElementById('secYou'); if (_sy && /读取中|loading/i.test(_sy.textContent)) _sy.textContent = t('sec.ipLoading');
  const _sl = document.getElementById('secList'); if (_sl && /^(加载中…|Loading…)$/.test(_sl.textContent.trim())) _sl.textContent = t('sec.loading');

  // 依赖语言的动态块重绘
  try{ renderKinds(); }catch(e){}
  try{ renderLegend(); }catch(e){}
  try{ if (typeof renderUserbox === 'function') renderUserbox(); }catch(e){}
  if (ME){
    try{ loadStats(); }catch(e){}
    // 常驻页面自动跟进：封段后 10 秒内上面的数字自己变，不必手刷
    try{
      if (!window.__statsTimer) window.__statsTimer = setInterval(()=>{ if (ME) loadStats(); }, 10000);
    }catch(e){}
    const um = document.getElementById('usersMask'); if (um && !um.hidden){ try{ loadUsers(); }catch(e){} }
    const sm = document.getElementById('secMask'); if (sm && !sm.hidden){ try{ loadSecurity(); }catch(e){} }
  }
}

/* ---------- 节点图标：一套自绘矢量图标 ----------
   以前借 emoji（💙🆔☎️🏠✉️⛄），问题是同一套图在 Windows / macOS 上长得完全不一样，
   打印、缩放也糊。现在改成一份路径数据两用：画布上用 Path2D 直接画（矢量、缩放不糊），
   HTML 里用同一份路径拼 <svg>，图和列表永远一致。
   造型思路：形状本身就要说明是什么 —— 人像=姓名、卡片=身份证、手机=电话、
   房子=地址、信封=邮编、公文包=经办人；主色近白，类型色只点在关键部位，
   所以在深色画布上靠着节点底色就能分辨类型，图标本身始终清晰。 */
const ICON_BASE = '#eaf1ff', ICON_LINE = 'rgba(8,14,24,.55)';
function rrPath(x, y, w, h, r){
  const k = Math.min(r, w/2, h/2);
  return `M${x+k} ${y}h${w-2*k}a${k} ${k} 0 0 1 ${k} ${k}v${h-2*k}a${k} ${k} 0 0 1 ${-k} ${k}`
       + `h${-(w-2*k)}a${k} ${k} 0 0 1 ${-k} ${-k}v${-(h-2*k)}a${k} ${k} 0 0 1 ${k} ${-k}z`;
}
function circlePath(cx, cy, r){
  return `M${cx-r} ${cy}a${r} ${r} 0 1 0 ${2*r} 0a${r} ${r} 0 1 0 ${-2*r} 0z`;
}
const ICON_ART = {
  name: [
    {d: circlePath(16, 11.2, 5.6)},
    {d: 'M5 27.4c0-6 4.9-9.6 11-9.6s11 3.6 11 9.6z'},
  ],
  idcard: [
    {d: rrPath(2.4, 8.2, 27.2, 15.6, 3.2)},
    {d: circlePath(9.8, 14.4, 3.6), accent: 1},
    {d: 'M5.2 22.4c0-2.1 2.1-3.3 4.6-3.3s4.6 1.2 4.6 3.3z', accent: 1},
    {d: rrPath(15.8, 12.2, 9.4, 2.3, 1.15), accent: 1},
    {d: rrPath(15.8, 17, 6.4, 2.3, 1.15), accent: 1},
  ],
  phone: [
    {d: rrPath(9.4, 3.4, 13.2, 25.2, 3.6)},
    {d: rrPath(11.9, 7.2, 8.2, 9.6, 1.5), accent: 1},
    {d: circlePath(16, 24.4, 1.9), accent: 1},
  ],
  address: [
    {d: 'M16 3.8 29 14.4a1.5 1.5 0 0 1-1 2.6H4a1.5 1.5 0 0 1-1-2.6z'},
    {d: rrPath(6, 16.2, 20, 12, 1.8)},
    {d: rrPath(12.8, 21, 6.4, 7.2, 1.3), accent: 1},
  ],
  postal: [
    {d: rrPath(2.6, 8.4, 26.8, 15.2, 2.4)},
    {d: 'M4.6 10.8 16 19.6 27.4 10.8', accent: 1, stroke: 2.3},
  ],
  agent: [
    {d: 'M11.6 10.2V8.6a1.9 1.9 0 0 1 1.9-1.9h5a1.9 1.9 0 0 1 1.9 1.9v1.6', accent: 1, stroke: 2.3},
    {d: rrPath(3.2, 9.9, 25.6, 15.2, 2.6)},
    {d: rrPath(13.4, 15.2, 5.2, 4.4, 1.2), accent: 1},
  ],
};
const _iconP2 = new Map();
function iconPaths(kind){
  if (_iconP2.has(kind)) return _iconP2.get(kind);
  const art = ICON_ART[kind];
  const out = art ? art.map(it => ({d: it.d, accent: it.accent, stroke: it.stroke, p: new Path2D(it.d)})) : null;
  _iconP2.set(kind, out);
  return out;
}
/* 画布上画：box = 图标外框边长（世界坐标，跟着节点大小走） */
function drawIconArt(kind, x, y, box){
  const art = iconPaths(kind);
  if (!art){
    ctx.beginPath(); ctx.arc(x, y, box*0.22, 0, 7);
    ctx.fillStyle = ICON_BASE; ctx.fill();
    return;
  }
  const c = (KIND[kind]||{}).color || '#8892a6';
  const s = box / 32;
  ctx.save();
  ctx.translate(x - box/2, y - box/2);
  ctx.scale(s, s);
  ctx.lineJoin = 'round'; ctx.lineCap = 'round';
  for (const it of art){
    if (it.stroke){ ctx.strokeStyle = c; ctx.lineWidth = it.stroke; ctx.stroke(it.p); continue; }
    ctx.fillStyle = it.accent ? c : ICON_BASE;
    ctx.fill(it.p);
    if (!it.accent){ ctx.strokeStyle = ICON_LINE; ctx.lineWidth = 1.4; ctx.stroke(it.p); }
  }
  ctx.restore();
}
/* HTML 里画：同一份路径拼 <svg> */
function iconHTML(kind, size){
  const art = ICON_ART[kind];
  const px = size || 14;
  const c = (KIND[kind]||{}).color || '#8892a6';
  if (!art) return `<svg class="ico" width="${px}" height="${px}" viewBox="0 0 32 32"><circle cx="16" cy="16" r="7" fill="${c}"/></svg>`;
  const body = art.map(it => it.stroke
    ? `<path d="${it.d}" fill="none" stroke="${c}" stroke-width="${it.stroke}" stroke-linecap="round" stroke-linejoin="round"/>`
    : `<path d="${it.d}" fill="${it.accent ? c : ICON_BASE}" stroke="${it.accent ? 'none' : ICON_LINE}" stroke-width="1.4" stroke-linejoin="round"/>`).join('');
  return `<svg class="ico" width="${px}" height="${px}" viewBox="0 0 32 32" aria-hidden="true">${body}</svg>`;
}

/* 当前登录帐号：{name, role, allow}；未登录时为 null */
let ME = null;

/* ---------- 左右栏：默认隐藏，可切换，记住选择 ---------- */
const PANEL_KEY = 'pii.panels';
function panelPref(){
  try{
    const v = JSON.parse(localStorage.getItem(PANEL_KEY) || 'null');
    if (v && typeof v.left === 'boolean' && typeof v.right === 'boolean') return v;
  }catch(e){}
  return {left:false, right:false};   // 默认都收起
}
const panels = panelPref();
function applyPanels(){
  const app = document.getElementById('app');
  app.classList.toggle('hide-left', !panels.left);
  app.classList.toggle('hide-right', !panels.right);
  document.getElementById('tglLeft').classList.toggle('on', panels.left);
  document.getElementById('tglRight').classList.toggle('on', panels.right);
  try{ localStorage.setItem(PANEL_KEY, JSON.stringify(panels)); }catch(e){}
  // 画布尺寸随栅格变化，重算一次
  requestAnimationFrame(()=>{ if (typeof resize === 'function') resize(); });
}
function togglePanel(side){
  panels[side] = !panels[side];
  applyPanels();
  if (panels[side] && side === 'right' && state.selected) loadDetail(state.selected);
}

const state = {
  nodes: new Map(),      // id -> node
  edges: [],             // {source,target,weight,family}
  edgeSet: new Set(),
  // 默认只看 姓名 / 身份证 / 电话 / 地址；邮编、经办人在设置里按需打开
  kinds: new Set(['name','idcard','phone','address']),
  infoPinned: false,
  filterPinned: false,    // 🎚 筛选面板被点住没（钉住后鼠标移开也不收起）
  seedId: null,           // 这一屏是从哪个节点查出来的
  seedKind: null,         // 它的类型（手机号 / 身份证时给关联线加箭头和流动）
  qseq: 0,                // 查询序号：新查询开始后，上一轮没返回的请求结果要作废
  searching: false,       // 查询请求在路上：输入框只读、查询按钮禁用
  inflight: new Set(),    // 正在请求中的节点 id：同一个节点只发一次，避免并发重复拉取
  // 用户明确要求「形态外的邻居也画出来」的节点：按 id 放行，清空查询时复位。
  // 形态规则默认仍然生效，这里只是让人能看见"为什么图上没有它"
  reveal: new Set(),
  flow: 0,                // 流动虚线的相位      // ⓘ 库概况被点住没（点住后不随鼠标移开而收起）
  // 严格位数：身份证只认 18 位、电话只认 11 位（挡掉 9 位序号、14 位占位号这类噪声）
  strict: true,
  // 性别 / 年龄范围 / 身份证归属地筛选：null 表示不限。只作用于 level≥1 的钻探结果，种子节点永远显示。
  filterSex: null,        // null | 'male' | 'female'
  filterAgeOn: false,     // 年龄过滤开关：勾选后年龄段才生效
  filterMinAge: 15,       // 数字（岁，下限，含），默认 15
  filterMaxAge: 25,       // 数字（岁，上限，含），默认 25
  filterRegion: '',       // 身份证归属地关键词（逗号/空格分隔，任一命中即保留）
  gen: 0,               // 图结构版本：每次查询/展开/清空 +1，邻接缓存据此失效
  lastQuery: '',        // 最近一次搜索词：切换类型开关后按新类型重查
  selected: null,
  view: {x:0, y:0, k:1},
  fitMinK: 0, fitMaxK: 0,   // 自动适配视图的缩放上下限（自动布局/自动排布后保持文字可读）
  drag: null,
  panning: null,
  pinch: null,        // 触屏双指缩放：{d, mx, my, k, wx, wy, zoom}
  pinchAt: 0,         // 双指手势结束时刻：吞掉随后浏览器补发的合成鼠标事件
  touchAt: 0,         // 单指触摸手势结束时刻：同样吞掉合成鼠标事件
  lpCtxAt: 0,         // 移动端长按弹出右键菜单的时刻：避免浏览器再甩一个 contextmenu 重复弹
  hover: null,
  // 三维球形视图：mode='3d' 时用球面坐标；yaw/pitch 是旋转角，zoom 是滚轮缩放
  mode: '2d',
  r3: { yaw: 0.55, pitch: -0.30, zoom: 1 },
  rot: null,          // 3D 里正在拖动旋转
  sphereGen: -1,      // 球面摆位对应的图版本，图变了就重摆
};

/* ---------- 画布 ---------- */
const cv = document.getElementById('cv');
const ctx = cv.getContext('2d');
let W=0, H=0, DPR=Math.min(devicePixelRatio||1, 2);

function resize(){
  const r = cv.parentElement.getBoundingClientRect();
  const ow = W, oh = H;
  W = r.width; H = r.height;
  cv.width = W*DPR; cv.height = H*DPR;
  ctx.setTransform(DPR,0,0,DPR,0,0);
  if (Math.abs(W-ow) < 1 && Math.abs(H-oh) < 1) { draw(); return; }
  // 侧栏开合改变了可用画布：自动取景状态下重新适配，否则只按中心偏移补偿，别打断用户手动的视图
  if (state.fitted) fitView();
  else { state.view.x += (W-ow)/2; state.view.y += (H-oh)/2; draw(); }
}
addEventListener('resize', resize);
// 侧栏显隐会改变画布宽度；grid 过渡结束和 ResizeObserver 都要重新量一次，否则视图仍按全宽居中
document.getElementById('app').addEventListener('transitionend', resize);
new ResizeObserver(resize).observe(document.getElementById('stage'));

/* ---------- 交叉消除：拉完一层后，把"绕着父节点转一点就能少交叉"的节点挪一挪 ---------- */
function segCross(a1, a2, b1, b2){
  const d = (o, p, q) => (p.x-o.x)*(q.y-o.y) - (p.y-o.y)*(q.x-o.x);
  const d1 = d(b1,b2,a1), d2 = d(b1,b2,a2), d3 = d(a1,a2,b1), d4 = d(a1,a2,b2);
  return ((d1 > 0 && d2 < 0) || (d1 < 0 && d2 > 0)) && ((d3 > 0 && d4 < 0) || (d3 < 0 && d4 > 0));
}

function edgeCrossings(limit){
  const E = state.edges.slice(0, limit || 360);
  let c = 0;
  for (let i=0;i<E.length;i++){
    const a1 = state.nodes.get(E[i].source), a2 = state.nodes.get(E[i].target);
    if (!a1 || !a2) continue;
    for (let j=i+1;j<E.length;j++){
      const b1 = state.nodes.get(E[j].source), b2 = state.nodes.get(E[j].target);
      if (!b1 || !b2) continue;
      if (a1 === b1 || a1 === b2 || a2 === b1 || a2 === b2) continue;  // 共用端点不算交叉
      if (segCross(a1, a2, b1, b2)) c++;
    }
  }
  return c;
}

function parentOfNode(n){
  for (const e of state.edges){
    const other = e.source === n.id ? e.target : (e.target === n.id ? e.source : null);
    if (other === null) continue;
    const m = state.nodes.get(other);
    if (m && (m.level||0) < (n.level||0)) return m;
  }
  return null;
}

/* 每个节点挂着哪些边（下标）：局部判交用，避免每次微调都全量 O(E²) */
function edgeIndexByNode(){
  const m = new Map();
  state.edges.forEach((e, i) => {
    if (!m.has(e.source)) m.set(e.source, []);
    if (!m.has(e.target)) m.set(e.target, []);
    m.get(e.source).push(i);
    m.get(e.target).push(i);
  });
  return m;
}
function edgeEndsAt(i){
  const e = state.edges[i];
  const a = state.nodes.get(e.source), b = state.nodes.get(e.target);
  return a && b ? [a, b] : null;
}
/* 只数「和这些节点相连的边」参与的交叉。改动一个节点时，其余边的相对关系没变，
   所以这个局部值的变化就等于全局交叉数的变化 —— 靠它才能在同样时间里试几百次。 */
function crossingsAround(ids, idx){
  const mine = new Set();
  for (const id of ids) for (const i of (idx.get(id) || [])) mine.add(i);
  let c = 0;
  const list = [...mine];
  for (const i of list){
    const pa = edgeEndsAt(i);
    if (!pa) continue;
    for (let j = 0; j < state.edges.length; j++){
      if (mine.has(j)) continue;
      const pb = edgeEndsAt(j);
      if (!pb) continue;
      if (pa[0] === pb[0] || pa[0] === pb[1] || pa[1] === pb[0] || pa[1] === pb[1]) continue;
      if (segCross(pa[0], pa[1], pb[0], pb[1])) c++;
    }
  }
  for (let x = 0; x < list.length; x++){
    const pa = edgeEndsAt(list[x]);
    if (!pa) continue;
    for (let y = x + 1; y < list.length; y++){
      const pb = edgeEndsAt(list[y]);
      if (!pb) continue;
      if (pa[0] === pb[0] || pa[0] === pb[1] || pa[1] === pb[0] || pa[1] === pb[1]) continue;
      if (segCross(pa[0], pa[1], pb[0], pb[1])) c++;
    }
  }
  return c;
}

/* 孩子绕着父节点怎么排才不乱：按「它们各自其他邻居的平均方位」排序再铺到圆环上。
   一个人名下几个号码，若各自都通到不同的地址，号码的方位就该跟那些地址对齐；
   否则每条边都要横穿别人的扇形 —— 交叉基本都是这么来的。 */
function orderChildrenByNeighbors(){
  const idx = edgeIndexByNode();
  for (const p of state.nodes.values()){
    const kids = [];
    for (const i of (idx.get(p.id) || [])){
      const e = state.edges[i];
      const oid = e.source === p.id ? e.target : e.source;
      if (oid === p.id) continue;
      const k = state.nodes.get(oid);
      if (k && (k.level||0) > (p.level||0) && shown(k)) kids.push(k);
    }
    if (kids.length < 2) continue;
    const want = k => {
      let sx = 0, sy = 0, n = 0;
      for (const i of (idx.get(k.id) || [])){
        const e = state.edges[i];
        const oid = e.source === k.id ? e.target : e.source;
        if (oid === p.id) continue;
        const m = state.nodes.get(oid);
        if (!m || !shown(m)) continue;
        sx += m.x; sy += m.y; n++;
      }
      return n ? Math.atan2(sy/n - p.y, sx/n - p.x) : Math.atan2(k.y - p.y, k.x - p.x);
    };
    const arr = kids.map(k => ({k, a: want(k)})).sort((u, v) => u.a - v.a);
    const base = arr[0].a;
    arr.forEach((o, i) => {
      const slot = ringSlot(i);
      const a = base + (slot.i + 0.5) / slot.cap * Math.PI * 2;
      o.k.homeR = slot.r;
      o.k.x = p.x + Math.cos(a) * slot.r;
      o.k.y = p.y + Math.sin(a) * slot.r;
      o.k.vx = o.k.vy = 0;
    });
  }
}

/* 交叉消除：绕着父节点转一点，或者跟同父的兄弟换个位置，
   只接受让交叉变少的走法。局部计数让每次尝试都很便宜，可以多试几百次。 */
function reduceCrossings(iters, keepFixed){
  const movable = [...state.nodes.values()].filter(n => (n.level||0) > 0 && shown(n) && !(keepFixed && n.fixed));
  if (movable.length < 3 || state.nodes.size > 260 || state.edges.length > 520) return 0;
  const idx = edgeIndexByNode();
  let cur = edgeCrossings();
  if (cur === 0) return 0;
  const tries = iters || 240;
  // 交叉消除每步是 O(E²) 的局部评估：给它一个时间预算，节点一多也不会把界面卡住
  const deadline = Date.now() + (tries > 150 ? 160 : 80);
  for (let k = 0; k < tries && cur > 0; k++){
    if ((k & 31) === 0 && Date.now() > deadline) break;
    const n = movable[(Math.random()*movable.length)|0];
    const p = parentOfNode(n);
    if (!p) continue;
    if (Math.random() < 0.7){
      // 旋转：半径不变，只挪角度
      const before = crossingsAround([n.id], idx);
      const ang = Math.atan2(n.y - p.y, n.x - p.x);
      const rad = Math.hypot(n.x - p.x, n.y - p.y) || 1;
      const step = (Math.random() < 0.5 ? -1 : 1) * (0.08 + Math.random()*0.5);
      const ox = n.x, oy = n.y;
      n.x = p.x + Math.cos(ang + step) * rad;
      n.y = p.y + Math.sin(ang + step) * rad;
      const after = crossingsAround([n.id], idx);
      if (after < before) cur += after - before;
      else { n.x = ox; n.y = oy; }
    } else {
      // 换位：同一个父节点下两个兄弟互换位置，一次消掉两条扇形边互相横穿
      const sibs = [];
      for (const i of (idx.get(p.id) || [])){
        const e = state.edges[i];
        const oid = e.source === p.id ? e.target : e.source;
        const m = state.nodes.get(oid);
        if (m && m !== n && (m.level||0) === (n.level||0) && shown(m) && !(keepFixed && m.fixed)) sibs.push(m);
      }
      if (!sibs.length) continue;
      const m = sibs[(Math.random()*sibs.length)|0];
      const before = crossingsAround([n.id, m.id], idx);
      const nx = n.x, ny = n.y, mx = m.x, my = m.y;
      n.x = mx; n.y = my; m.x = nx; m.y = ny;
      const after = crossingsAround([n.id, m.id], idx);
      if (after < before) cur += after - before;
      else { n.x = nx; n.y = ny; m.x = mx; m.y = my; }
    }
  }
  return Math.max(0, cur);
}

/* ---------- 力导向 ---------- */

/* 子节点一多，父子之间的连线就该主动变长，否则新拉出来的子节点只能叠在旧节点身上。
   但「变长」要按面积算，不能按周长算：老做法把第 k 个孩子摆到同一圈上、半径随 k 线性增长
   （r ≈ k·gap/2π），45 个孩子就要 600px 的辐条，一按「适配」整张图缩成小字。
   现在改成「同心带」：一圈装不下就往外再开一圈，每圈只加一个带间距，
   半径随孩子数按 √k 增长（45 个孩子最外圈约 360px），线短了，图也不散。 */
const GAP_MIN  = 76;    // 同圈相邻子节点的最小弧长（世界坐标）：够放图标 + 两行标签
const RING0    = 96;    // 第一圈半径（父 → 子）
const BAND_GAP = 88;    // 带与带之间的径向间距
const RING_MAX = 8;     // 最多往外铺几带，防病态数据把图拉飞

/* 第 idx 个子节点落在第几带、带内第几个、这一带能放几个 */
function ringSlot(idx, gap){
  const g = gap || GAP_MIN;
  let r = RING0, i = Math.max(0, idx|0), band = 0;
  for (;;){
    const cap = Math.max(6, Math.floor(2*Math.PI*r / g));
    if (i < cap || band >= RING_MAX) return {r, i, cap, band};
    i -= cap; r += BAND_GAP; band++;
  }
}

/* 拖拽 / 手动摆放相关参数：
   - 拖拽中的节点：相关连线明显变软、目标长度拉长，只轻轻带一下邻居，避免一串节点跟过来挤成一团；
   - 松手后节点钉在落点（fixed），相关连线保持较舒缓的长度，邻居慢慢靠拢，节点本身绝不回弹。 */
const SPRING_K = 0.012;          // 普通连线弹簧刚度
const DRAG_SPRING_K = 0.0008;    // 拖拽节点相关连线：刚度约为普通的 1/15，邻居只轻微跟随
const PIN_SPRING_K = 0.002;      // 松手后钉住节点的相关连线：继续柔和牵引邻居
const DRAG_EDGE_EXTRA = 1.0;     // 拖拽相关连线额外长度比例：至少拉长到 2 倍目标长度
const PIN_EDGE_EXTRA = 0.6;      // 松手后钉住节点的相关连线保持更长

function tick(n){
  // 只让"真的画出来"的节点参与力学：被挡掉的座机、孤立地址不该继续占着版面
  const nodes = [...state.nodes.values()].filter(shown);
  const act = new Set(nodes.map(p => p.id));
  const cx = W/2, cy = H/2;
  const dragId = state.drag ? state.drag.id : null;
  const isPinned = p => !!p.fixed || p.id === dragId;
  // 斥力
  for (let i=0;i<nodes.length;i++){
    const a = nodes[i];
    const ra = nodeClearance(a);
    const pa = isPinned(a);
    for (let j=i+1;j<nodes.length;j++){
      const b = nodes[j];
      const pb = isPinned(b);
      if (pa && pb) continue;
      let dx = b.x-a.x, dy = b.y-a.y;
      let d2 = dx*dx+dy*dy || 0.01;
      if (d2 > 250000) continue;
      const d = Math.sqrt(d2);
      let f = 820 / d2;
      // 近距硬核：进到两节点安全半径之内时再叠一层强斥力，避免贴在一起
      const need = ra + nodeClearance(b);
      if (d < need) f += (need - d) * 0.10;
      // 拖拽/固定节点与普通节点之间大幅减弱斥力，避免把周围节点压到一起
      if (pa || pb) f *= (dragId && (a.id === dragId || b.id === dragId)) ? 0.12 : 0.35;
      const fx = dx/d*f, fy = dy/d*f;
      if (!pa){ a.vx -= fx; a.vy -= fy; }
      if (!pb){ b.vx += fx; b.vy += fy; }
    }
  }
  // 弹簧：目标长度不再固定——父节点孩子多，这一圈就被拉长，新出来的孩子才有地方站
  for (const e of state.edges){
    if (!act.has(e.source) || !act.has(e.target)) continue;
    const a = state.nodes.get(e.source), b = state.nodes.get(e.target);
    if (!a || !b) continue;
    const pa = isPinned(a), pb = isPinned(b);
    if (pa && pb) continue;
    let dx = b.x-a.x, dy = b.y-a.y;
    const d = Math.sqrt(dx*dx+dy*dy) || 0.01;
    // 深的那头是子节点，它记着自己该待的圈半径（homeR）；子节点多，这条边就更长
    const deep = (a.level||0) >= (b.level||0) ? a : b;
    const base = 72 + 24*Math.min(3, Math.log2(1+(e.weight||1)));
    let target = Math.max(base, deep.homeR || 0);
    let stiff = SPRING_K;
    if (pa || pb){
      const dragging = dragId && (a.id === dragId || b.id === dragId);
      if (dragging){
        stiff = DRAG_SPRING_K;
        target *= 1 + DRAG_EDGE_EXTRA;
      } else {
        stiff = PIN_SPRING_K;
        target *= 1 + PIN_EDGE_EXTRA;
      }
    } else if (dragId){
      stiff *= 0.45;   // 拖拽期间其余弹簧同步放缓，减少整张图跟着晃动
    }
    const f = (d - target) * stiff;
    const fx = dx/d*f, fy = dy/d*f;
    if (!pa){ a.vx += fx; a.vy += fy; }
    if (!pb){ b.vx -= fx; b.vy -= fy; }
  }
  // 向心 + 阻尼（被钉住 / 正在拖拽的节点不参与，位置保持不动）
  for (const p of nodes){
    if (isPinned(p)){
      p.vx = p.vy = 0;
      continue;
    }
    p.vx += (cx - p.x) * 0.0016;
    p.vy += (cy - p.y) * 0.0016;
    p.vx *= 0.86; p.vy *= 0.86;
    const sp = Math.hypot(p.vx, p.vy);
    const cap = 24;
    if (sp > cap){ p.vx = p.vx/sp*cap; p.vy = p.vy/sp*cap; }
    p.x += p.vx; p.y += p.vy;
    if (n > 250) break;
  }
  // 被拖的节点永远停在光标上：给它无穷大的"质量"，别让斥力把它推开
  if (state.drag){
    const dn = state.nodes.get(state.drag.id);
    if (dn){
      dn.x = state.drag.tx; dn.y = state.drag.ty;
      dn.vx = dn.vy = 0;
    }
  }
}

let simLeft = 0;
let autoFit = false;
function runSim(ticks){
  // 先同步跑一段（rAF 在后台标签页会被节流，甚至一次不来），
  // 这样即使动画没跑完，布局和取景也已经是收敛后的样子
  const warm = Math.min(ticks, 170);
  for (let i = 0; i < warm; i++) tick(6);
  const left = ticks - warm;
  if (left <= 0){ autoFit = false; fitView(); draw(); return; }
  fitView();
  simLeft = Math.max(simLeft, left);
  if (!animating) loop();
}

/* ---------- 自动布局：均匀分布 + 有界边长 ----------
   旧力学只看 500px 以内的斥力，且弹簧目标长度直接跟着扇环半径走：
   节点会一头抱团、一头甩出很长的线。新布局：
   - 椭圆按画布宽高比初始化（黄金角均匀铺开），不再全挤进一个窄圆盘；
   - 长程 1/d 斥力 + 硬碰撞，把节点推匀，避免局部过密；
   - 弹簧目标长度只由边权与端点度数温和决定并封顶，超长边额外强拉回；
   - 软椭圆边界阻止个别节点飞远，内部不加统一向心挤压力。 */
function layoutAspect(){
  return W > 0 && H > 0 ? Math.max(0.75, Math.min(2.4, W / H)) : 1.6;
}

function layoutGapFor(N){
  return N > 500 ? 74 : (N > 250 ? 80 : 88);
}

/* 树状初始位置：以根为极坐标原点，按「子树叶子数」分配角度扇区，
   子节点按同心带铺开（见 ringSlot）。这样：
   - 分支多的地方扇区宽、分支少的地方扇区窄，四周密度自然均匀，不会一边挤成坨一边空着；
   - 每个孩子的落点半径只由「它在本父节点的第几带」决定，父子连线长度有上界，
     不会再出现一根 900px 的辐条把整张图撑开、其余节点挤成一团；
   - 不同重启（variant）只改起始角与微小抖动，用来挑分布最好的一次。 */
function seedTreeLayout(ns, variant){
  if (!ns.length) return;
  const known = new Set(ns.map(n => n.id));
  const adj = new Map(ns.map(n => [n.id, []]));
  for (const e of state.edges){
    if (!known.has(e.source) || !known.has(e.target)) continue;
    adj.get(e.source).push(e.target);
    adj.get(e.target).push(e.source);
  }
  const seen = new Set();
  const comps = [];
  for (const n of ns){
    if (seen.has(n.id)) continue;
    const comp = [];
    const q = [n.id];
    seen.add(n.id);
    while (q.length){
      const id = q.shift();
      comp.push(id);
      for (const oid of adj.get(id)) if (!seen.has(oid)){ seen.add(oid); q.push(oid); }
    }
    comps.push(comp);
  }
  const aspect = layoutAspect();
  const ga = Math.PI * (3 - Math.sqrt(5));
  const cx0 = W / 2, cy0 = H / 2;
  const vj = (variant || 0) * 0.41;

  comps.forEach((comp, ci) => {
    const rootId = comp.find(id => (state.nodes.get(id).level || 0) === 0) || comp[0];
    const root = state.nodes.get(rootId);
    if (!root) return;
    // 多个连通分量：根沿椭圆散开，各自的子树绕自己展开，不会互相压在同一处
    if (comps.length > 1){
      const rr = Math.sqrt((ci + 0.5) / comps.length) * 0.38 * Math.min(W, H);
      const ang = ci * ga + vj;
      root.x = cx0 + Math.cos(ang) * rr * Math.min(1.9, aspect);
      root.y = cy0 + Math.sin(ang) * rr;
    } else {
      root.x = cx0; root.y = cy0;
    }
    root.vx = root.vy = 0;
    const rootX = root.x, rootY = root.y;

    // BFS 生成树：交叉边不参与摆位（交给力学与交叉消除处理）
    const parent = new Map([[rootId, null]]);
    const kids = new Map([[rootId, []]]);
    const q = [rootId];
    while (q.length){
      const id = q.shift();
      for (const oid of adj.get(id)){
        if (parent.has(oid)) continue;
        parent.set(oid, id);
        kids.get(id).push(oid);
        kids.set(oid, []);
        q.push(oid);
      }
    }
    // 子树权重 = 叶子数：扇区按它分，分支多的占更宽的角度
    const weight = new Map();
    const order = [];
    const st = [[rootId, 0]];
    while (st.length){
      const [id, phase] = st.pop();
      if (phase === 0){ st.push([id, 1]); for (const k of kids.get(id) || []) st.push([k, 0]); }
      else order.push(id);
    }
    for (const id of order){
      let w = 0;
      for (const k of kids.get(id) || []) w += weight.get(k) || 1;
      weight.set(id, Math.max(1, w));
    }

    const put = (n, r, ang) => {
      n.x = rootX + Math.cos(ang) * r;
      n.y = rootY + Math.sin(ang) * r;
      n.vx = n.vy = 0;
      n.rr = r;          // 到根的半径，用来识别「还没被摆过」的孤立节点
    };
    const rec = (id, r, a0, a1) => {
      const list = (kids.get(id) || [])
        .map(k => state.nodes.get(k))
        .filter(Boolean)
        .sort((a, b) => (weight.get(b.id) || 1) - (weight.get(a.id) || 1)
          || ((a.level || 0) - (b.level || 0))
          || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
      if (!list.length) return;
      const width = a1 - a0;
      let idx = 0, band = 0;
      while (idx < list.length && band < RING_MAX){
        band++;
        const rk = r + RING0 + (band - 1) * BAND_GAP;
        // 这一带在扇区里放得下几个：按弧长算
        const capArc = Math.max(1, Math.floor(width * rk / GAP_MIN));
        const take = Math.min(capArc, list.length - idx);
        const slice = list.slice(idx, idx + take);
        idx += take;
        let tw = 0;
        for (const c of slice) tw += weight.get(c.id) || 1;
        let cur = a0;
        for (const c of slice){
          const wc = width * ((weight.get(c.id) || 1) / Math.max(1, tw));
          const jit = variant ? ((Math.sin((variant + 1) * 12.9898 + cur * 78.233) * 43758.5453) % 1) * 0.02 : 0;
          put(c, rk, cur + wc / 2 + jit);
          c.homeR = Math.max(GAP_MIN * 0.92, rk - r);
          rec(c.id, rk, cur, cur + wc);
          cur += wc;
        }
      }
      // 病态数据超出 RING_MAX：剩下的沿最外带绕一圈，交给重叠消除去推
      if (idx < list.length){
        const rk = r + RING0 + RING_MAX * BAND_GAP;
        const rest = list.slice(idx);
        rest.forEach((c, i) => {
          put(c, rk, a0 + (i + 0.5) / rest.length * width);
          c.homeR = Math.max(GAP_MIN * 0.92, rk - r);
          rec(c.id, rk, a0, a1);
        });
      }
    };
    put(root, 0, 0);
    rec(rootId, 0, -Math.PI / 2 + vj, -Math.PI / 2 + vj + Math.PI * 2);

    // 理论上没有的孤立节点：散在根附近，别留在 (0,0)
    let ai = 0;
    for (const id of comp){
      const n = state.nodes.get(id);
      if (!n || id === rootId || (n.rr || 0) > 0) continue;
      put(n, 150, ai++ * ga + vj);
    }
  });
}

/* 力导向微调。跟旧版的区别：
   1. 期望边长沿用种子/当前几何长度（clamp 到 [76, 360]），不再压到 112 的封顶值
      —— 否则种子刚按带铺好的结构会被弹簧一把拽回去，长边短边重新搅成团；
   2. 斥力改成空间网格内的近场（单元格 320px，只算 3×3 邻格），N² 变 O(N·k)；
      远处靠软椭圆边界与弹簧维持，不再用 1/d 长程项把整张图撑成一个空心环；
   3. 保留硬碰撞与退火，手动钉住的节点（keepFixed）不动。 */
function relaxLayout(iterations, opts){
  opts = opts || {};
  const nodes = [...state.nodes.values()].filter(shown);
  const N = nodes.length;
  if (N < 2) return;
  const idxOf = new Map();
  nodes.forEach((n, i) => idxOf.set(n.id, i));
  const deg = new Int32Array(N);
  const raw = [];
  for (const e of state.edges){
    const ai = idxOf.get(e.source), bi = idxOf.get(e.target);
    if (ai === undefined || bi === undefined) continue;
    deg[ai]++; deg[bi]++;
    raw.push({ai, bi, w: Math.max(1, Math.min(20, e.weight || 1))});
  }
  // 期望边长用「结构」算，不用「当前位置」算：位置会随多次查询漂移，
  // 拿漂移后的距离当目标，图就一轮比一轮散（这正是「线越来越长」的来源）。
  // 具体目标：基础 96 + 按两端度数温和加长，封顶 200；子节点一多，
  // 硬碰撞自然会把它推到外一带去，不会把线拉到 600+。
  const LEN_MAX = 200;
  const edges = raw.map(it => {
    const da = deg[it.ai], db = deg[it.bi];
    let len = 96 + 10 * Math.log2(1 + it.w) + 6 * Math.log2(1 + Math.min(40, Math.max(da, db)));
    len = Math.max(GAP_MIN * 0.95, Math.min(LEN_MAX, len));
    return {ai: it.ai, bi: it.bi, len};
  });
  const keepFixed = !!opts.keepFixed;
  const dragId = state.drag ? state.drag.id : null;
  const pinned = new Uint8Array(N);
  const clear = new Float64Array(N);
  const charge = new Float64Array(N);
  for (let i = 0; i < N; i++){
    const n = nodes[i];
    pinned[i] = keepFixed && (!!n.fixed || n.id === dragId) ? 1 : 0;
    clear[i] = nodeClearance(n);
    charge[i] = 1 + 0.10 * Math.min(18, deg[i]);
  }
  const aspect = layoutAspect();
  const cx = W / 2, cy = H / 2;
  const gap = layoutGapFor(N);
  const softB = Math.max(240, Math.sqrt(N * gap * gap * 1.05 / (Math.PI * aspect)));
  const softA = softB * aspect;
  const softOuter = Math.max(softA, softB) * 2.6;
  const total = Math.max(1, iterations | 0);
  const startAlpha = opts.startAlpha != null ? opts.startAlpha : 1;
  const fxArr = new Float64Array(N), fyArr = new Float64Array(N);

  // 空间网格
  const CELL = 320;
  const grid = new Map();
  const gkey = (gx, gy) => gx * 8192 + gy;

  for (let it = 0; it < total; it++){
    const t = total > 1 ? it / (total - 1) : 0;
    const alpha = startAlpha * (1 - 0.94 * Math.min(1, t));
    fxArr.fill(0); fyArr.fill(0);

    grid.clear();
    for (let i = 0; i < N; i++){
      const k = gkey(Math.floor(nodes[i].x / CELL), Math.floor(nodes[i].y / CELL));
      let arr = grid.get(k);
      if (!arr){ arr = []; grid.set(k, arr); }
      arr.push(i);
    }
    for (let i = 0; i < N; i++){
      const a = nodes[i], ra = clear[i], qa = charge[i];
      const gx = Math.floor(a.x / CELL), gy = Math.floor(a.y / CELL);
      for (let ox = -1; ox <= 1; ox++) for (let oy = -1; oy <= 1; oy++){
        const arr = grid.get(gkey(gx + ox, gy + oy));
        if (!arr) continue;
        for (const j of arr){
          if (j <= i) continue;
          const b = nodes[j];
          let dx = b.x - a.x, dy = b.y - a.y;
          let d2 = dx * dx + dy * dy;
          if (d2 < 1e-4){
            const ang = (i * 2.399 + j * 1.618) % (Math.PI * 2);
            dx = Math.cos(ang) * 0.6; dy = Math.sin(ang) * 0.6; d2 = 0.36;
          }
          const d = Math.sqrt(d2), ux = dx / d, uy = dy / d;
          let f = 900 * Math.sqrt(qa * charge[j]) / ((d + 14) * (d + 14));
          // 碰撞间距留一点余量（×1.12）：只贴到「刚好不重叠」看起来仍然是一团，
          // 留 12% 空气既不会把图撑大多少，观感明显更匀
          const need = (ra + clear[j]) * 1.12;
          if (d < need) f += (need - d) * 1.15;
          f *= alpha;
          const ffx = ux * f, ffy = uy * f;
          fxArr[i] -= ffx; fyArr[i] -= ffy;
          fxArr[j] += ffx; fyArr[j] += ffy;
        }
      }
    }
    // 弹簧：目标长度就是种子给的局部间距；只对明显拉长/压扁的边加额外修正
    for (const ed of edges){
      const ai = ed.ai, bi = ed.bi;
      if (pinned[ai] && pinned[bi]) continue;
      const a = nodes[ai], b = nodes[bi];
      const dx = b.x - a.x, dy = b.y - a.y;
      const d = Math.sqrt(dx * dx + dy * dy) || 0.01;
      const ux = dx / d, uy = dy / d;
      let f = (d - ed.len) * 0.035 * alpha;
      if (d > ed.len * 1.45) f += (d - ed.len * 1.45) * 0.16 * alpha;
      if (d < ed.len * 0.6) f -= (ed.len * 0.6 - d) * 0.07 * alpha;
      const ffx = ux * f, ffy = uy * f;
      if (!pinned[ai]){ fxArr[ai] += ffx; fyArr[ai] += ffy; }
      if (!pinned[bi]){ fxArr[bi] -= ffx; fyArr[bi] -= ffy; }
    }
    for (let i = 0; i < N; i++){
      const n = nodes[i];
      if (pinned[i]){ n.vx = n.vy = 0; continue; }
      const dx = n.x - cx, dy = n.y - cy;
      const u = Math.sqrt((dx/(softA||1))*(dx/(softA||1)) + (dy/(softB||1))*(dy/(softB||1)));
      if (u > 0.9){
        const dd = Math.sqrt(dx*dx + dy*dy) || 1;
        const pull = (u - 0.9) * 0.5 * Math.min(4, u) * alpha;
        fxArr[i] -= dx / dd * pull;
        fyArr[i] -= dy / dd * pull;
      }
      fxArr[i] -= dx * 0.00002 * alpha;
      fyArr[i] -= dy * 0.00002 * alpha;
      n.vx = (n.vx + fxArr[i]) * 0.72;
      n.vy = (n.vy + fyArr[i]) * 0.72;
      const cap = 5 + 14 * alpha;
      const sp = Math.sqrt(n.vx*n.vx + n.vy*n.vy);
      if (sp > cap){ n.vx = n.vx / sp * cap; n.vy = n.vy / sp * cap; }
      n.x += n.vx; n.y += n.vy;
    }
  }
}

/* 密度均衡：种子和力学之后，局部仍会「一边挤、一边空」。
   这里按第 3 近邻距离量局部密度，比目标密就沿邻居方向推开；只推不拉
   （拉会把不同分支重新挤到一起），推完做少量重叠消除，整体收紧交给 tightenLayout。 */
function evenDensity(rounds, keepFixed){
  const ns = [...state.nodes.values()].filter(shown);
  const N = ns.length;
  if (N < 10) return;
  const K = 6, CELL = 180;
  const grid = new Map();
  const gkey = (gx, gy) => gx * 8192 + gy;
  const knn = (i) => {
    const n = ns[i];
    const gx = Math.floor(n.x / CELL), gy = Math.floor(n.y / CELL);
    const out = [];
    for (let ring = 1; ring <= 5; ring++){
      for (let ox = -ring; ox <= ring; ox++) for (let oy = -ring; oy <= ring; oy++){
        if (Math.max(Math.abs(ox), Math.abs(oy)) !== ring) continue;
        const arr = grid.get(gkey(gx + ox, gy + oy));
        if (!arr) continue;
        for (const j of arr) if (j !== i){
          const ex = ns[j].x - n.x, ey = ns[j].y - n.y;
          out.push([Math.sqrt(ex*ex + ey*ey), j]);
        }
      }
      out.sort((a, b) => a[0] - b[0]);
      if (out.length >= K && out[K - 1][0] < (ring - 1) * CELL) break;
    }
    out.sort((a, b) => a[0] - b[0]);
    return out.slice(0, K);
  };
  for (let rd = 0; rd < (rounds || 4); rd++){
    grid.clear();
    for (let i = 0; i < N; i++){
      const k = gkey(Math.floor(ns[i].x / CELL), Math.floor(ns[i].y / CELL));
      let arr = grid.get(k);
      if (!arr){ arr = []; grid.set(k, arr); }
      arr.push(i);
    }
    if (rd === 0){
      // 目标间距只在第一轮量一次：用全图中位数，避免「密的地方把自己当标准」
      const all = [];
      for (let i = 0; i < N; i++){
        const kk = knn(i);
        if (kk.length) all.push(kk[Math.min(kk.length - 1, 2)][0]);
      }
      all.sort((a, b) => a - b);
      evenDensity._T = all.length ? all[Math.floor(all.length / 2)] : 0;
    }
    const T = evenDensity._T || 0;
    if (!T) return;
    let moved = 0;
    for (let i = 0; i < N; i++){
      const n = ns[i];
      if (keepFixed && n.fixed) continue;
      const kk = knn(i);
      if (kk.length < 2) continue;
      let m = 0;
      for (const it2 of kk) m += it2[0];
      m /= kk.length;
      if (m >= T * 0.82) continue;                 // 不比目标密就不动
      const push = Math.min(16, (T * 0.82 - m) * 0.4);
      let ax = 0, ay = 0;
      for (const it2 of kk){
        const j = it2[1];
        const dx = n.x - ns[j].x, dy = n.y - ns[j].y;
        const dd = Math.sqrt(dx*dx + dy*dy) || 1;
        ax += dx / dd; ay += dy / dd;
      }
      const al = Math.sqrt(ax*ax + ay*ay);
      if (al < 1e-6) continue;
      n.x += ax / al * push;
      n.y += ay / al * push;
      n.vx = n.vy = 0;
      moved++;
    }
    if (!moved) break;
    resolveOverlaps(6, keepFixed);
  }
}

/* 一次完整的自动布局（查询 / 展开后自动调用）：保留手动钉住的节点。
   摆位的主要工作在「增量插入（带排布）」和「自动布局（种子 + 密度均衡）」里已经做完，
   这里只做轻量修整 —— 老版本每次都跑 180~250 轮全局力学，既慢，又会把刚排好的结构
   重新搅成「一根长线 + 一团挤」，正是用户看到的「线太长 / 太密集」。 */
function layout(){
  autoFit = false;
  const locked = [...state.nodes.values()].filter(n => n.fixed && shown(n)).map(n => ({n, x:n.x, y:n.y}));
  const ns = [...state.nodes.values()].filter(shown);
  if (!ns.length){ draw(); return; }
  const N = ns.length;
  relaxLayout(N > 320 ? 60 : 110, {keepFixed: true});
  evenDensity(N > 320 ? 3 : 5, true);
  settleOverlaps(3);
  reduceCrossings(N > 260 ? 60 : 140, true);
  settleOverlaps(2);
  for (const it of locked){ it.n.x = it.x; it.n.y = it.y; it.n.vx = it.n.vy = 0; }
  state.gen++;
  fitView(AUTO_MIN_K, 0);   // 自动排布后至少保持 100% 缩放，保证节点文字看得清
  draw();
}

let animating = false;
function loop(){
  if (animating) return;
  animating = true;
  const step = () => {
    if (state.mode === '3d'){ draw(); }   // 三维没有力导向要算，只重画（流动虚线要靠它）
    else if (simLeft > 0){ tick(6); simLeft -= 1; }
    else if (state.drag){ tick(2); }      // 拖动时邻居按弹簧慢慢跟过来
    if (flowEdgeOn()) state.flow = (state.flow + 1.5) % 360;   // 虚线往外流
    if (state.mode !== '3d') draw();
    if ((state.mode === '3d' && flowEdgeOn()) || simLeft > 0 || state.drag || state.panning || flowEdgeOn()){ requestAnimationFrame(step); }
    else {
      if (autoFit){ autoFit = false; fitView(); }
      animating = false;
    }
  };
  requestAnimationFrame(step);
}

/* ---------- 三维球形视图 ----------
   不是另一套数据：还是同一张图，只是把位置摆到球面上（查询的种子在球心，
   邻居按层级往外铺），透视投影之后用同一批图标、标签、流动线画出来。
   拖动旋转、滚轮缩放，点击 / Ctrl+点击 / Alt+点击 / 右键菜单的行为与二维完全一致。 */
const SHELL = [0.0, 0.72, 0.94, 1.0];        // 层级 → 半径（单位球）
function shellOf(n){ return SHELL[Math.min(SHELL.length-1, (n.level||0))]; }

/* 确定性伪随机：同一张图每次进来分布一致，方便前后对比 */
let _r3seed = 0x9e3779b9;
function r3rand(){ _r3seed = (_r3seed * 1664525 + 1013904223) >>> 0; return _r3seed / 4294967296; }

/* 摆位：先按黄金角均匀铺在球面上，再让相连的节点互相靠拢 */
function ensureSphere(force){
  if (!force && state.sphereGen === state.gen) return;
  state.sphereGen = state.gen;
  const ns = [...state.nodes.values()].filter(shown);
  const ga = Math.PI * (3 - Math.sqrt(5));
  ns.forEach((n, i) => {
    if (n.s3) return;                        // 已在球上的节点不跳位置
    const y = 1 - ((i + 0.5) / Math.max(1, ns.length)) * 2;
    const r = Math.sqrt(Math.max(0, 1 - y*y));
    const th = ga * i;
    n.s3 = { x: Math.cos(th)*r, y, z: Math.sin(th)*r };
  });
  relaxSphere(ns);
}

/* 边当弹簧、随机采样当斥力，每轮之后重新归一化 ——
   归一化本身保证球不会塌成一团，斥力只负责把无关的部分推开。 */
function relaxSphere(ns){
  if (ns.length < 2) return;
  const idx = new Map(ns.map((n,i)=>[n.id,i]));
  const adj = ns.map(()=>[]);
  for (const e of state.edges){
    const i = idx.get(e.source), j = idx.get(e.target);
    if (i === undefined || j === undefined) continue;
    adj[i].push(j); adj[j].push(i);
  }
  const iters = ns.length > 2500 ? 60 : 160;
  const samples = Math.min(ns.length - 1, ns.length > 1200 ? 6 : 20);
  const fx = new Float64Array(ns.length), fy = new Float64Array(ns.length), fz = new Float64Array(ns.length);
  for (let it = 0; it < iters; it++){
    fx.fill(0); fy.fill(0); fz.fill(0);
    for (let i = 0; i < ns.length; i++){
      const a = ns[i].s3;
      for (const j of adj[i]){
        const b = ns[j].s3;
        fx[i] += (b.x-a.x)*0.020; fy[i] += (b.y-a.y)*0.020; fz[i] += (b.z-a.z)*0.020;
      }
      // 斥力：隔着球的对面几乎没有作用，近处要够硬 —— 上限 0.5，避免两个几乎重合的点把力放大到爆
      for (let k = 0; k < samples; k++){
        const j = (r3rand()*ns.length)|0;
        if (j === i) continue;
        const b = ns[j].s3;
        const dx = a.x-b.x, dy = a.y-b.y, dz = a.z-b.z;
        const d2 = dx*dx + dy*dy + dz*dz + 1e-4;
        const f = Math.min(0.5, 0.050 / d2);
        fx[i] += dx*f; fy[i] += dy*f; fz[i] += dz*f;
      }
      // 切向微扰：纯径向力会让点在球面上原地不动，加一点抖动才能散开
      fx[i] += (r3rand() - 0.5) * 0.02;
      fy[i] += (r3rand() - 0.5) * 0.02;
      fz[i] += (r3rand() - 0.5) * 0.02;
    }
    for (let i = 0; i < ns.length; i++){
      const v = ns[i].s3;
      const x = v.x + fx[i], y = v.y + fy[i], z = v.z + fz[i];
      const d = Math.hypot(x, y, z) || 1;
      v.x = x/d; v.y = y/d; v.z = z/d;
    }
  }
}

/* 三维 → 屏幕：绕 Y 转（左右拖）→ 绕 X 转（上下拖）→ 透视缩放 */
function rot3(x, y, z){
  const {yaw, pitch} = state.r3;
  const cy = Math.cos(yaw), sy = Math.sin(yaw);
  const x1 =  x*cy + z*sy;
  const z1 = -x*sy + z*cy;
  const cp = Math.cos(pitch), sp = Math.sin(pitch);
  const y1 = y*cp - z1*sp;
  const z2 = y*sp + z1*cp;
  return {x: x1, y: y1, z: z2};
}

function proj3(n){
  const d = n.s3 || {x:0, y:0, z:1};
  const sh = shellOf(n);
  const v = rot3(d.x*sh, d.y*sh, d.z*sh);
  const R = Math.min(W, H) * 0.40 * state.r3.zoom;
  const f = 2.8, sc = Math.max(0.62, f / Math.max(0.45, f - v.z));
  return {x: W/2 + v.x*R*sc, y: H/2 - v.y*R*sc, z: v.z, sc};
}

/* 球面网格：纬线 + 经线，只做观感，不参与命中判定 */
function drawSphereGrid(){
  const R = Math.min(W, H) * 0.40 * state.r3.zoom;
  const f = 2.8;
  const put = (x, y, z) => {
    const v = rot3(x, y, z);
    const sc = Math.max(0.62, f / Math.max(0.45, f - v.z));
    return {x: W/2 + v.x*R*sc, y: H/2 - v.y*R*sc};
  };
  ctx.save();
  ctx.lineWidth = 1;
  for (const lat of [-60, -30, 0, 30, 60]){
    const la = lat*Math.PI/180, r = Math.cos(la), yy = Math.sin(la);
    ctx.beginPath();
    for (let a = 0; a <= 64; a++){
      const th = a/64*Math.PI*2;
      const p = put(Math.cos(th)*r, yy, Math.sin(th)*r);
      a ? ctx.lineTo(p.x, p.y) : ctx.moveTo(p.x, p.y);
    }
    ctx.strokeStyle = `rgba(120,160,210,${lat === 0 ? 0.20 : 0.11})`;
    ctx.stroke();
  }
  for (let k = 0; k < 6; k++){
    const ph = k/6*Math.PI;
    ctx.beginPath();
    for (let a = 0; a <= 48; a++){
      const th = a/48*Math.PI*2;
      const x = Math.cos(th)*Math.cos(ph), y = Math.sin(th), z = Math.cos(th)*Math.sin(ph);
      const p = put(x, y, z);
      a ? ctx.lineTo(p.x, p.y) : ctx.moveTo(p.x, p.y);
    }
    ctx.strokeStyle = 'rgba(120,160,210,.09)';
    ctx.stroke();
  }
  ctx.restore();
}

/* 命中判定用投影后的屏幕坐标，和肉眼看到的一致 */
function pick3(px, py){
  ensureSphere();
  let best = null, bd = 1e9;
  for (const n of state.nodes.values()){
    if (!shown(n)) continue;
    const p = proj3(n);
    const r = Math.max(6, radius(n) * Math.min(1.5, p.sc));
    const d = Math.hypot(p.x - px, p.y - py);
    if (d < r + 7 && d < bd){ bd = d; best = n; }
  }
  return best;
}

function draw3D(){
  ensureSphere();
  ctx.clearRect(0, 0, W, H);
  _flowRingSeen = new Set();
  drawSphereGrid();

  const hoverNode = state.hover && state.nodes.get(state.hover) || null;
  const hl = hoverNode ? neighborsOf(hoverNode.id) : null;
  const hlColor = hoverNode ? ((KIND[hoverNode.kind]||{}).color || '#9ec1e8') : '#9ec1e8';

  const P = new Map(), nodes = [];
  for (const n of state.nodes.values()){
    if (!shown(n)) continue;
    P.set(n.id, proj3(n));
    nodes.push(n);
  }

  const flowOn = flowEdgeOn();
  const es = [];
  for (const e of state.edges){
    const a = P.get(e.source), b = P.get(e.target);
    if (!a || !b) continue;
    es.push([e, a, b, (a.z + b.z) / 2]);
  }
  es.sort((p, q) => p[3] - q[3]);        // 后面的先画

  for (const [e, a, b, zm] of es){
    const hot = hl && hl.has(e.source) && hl.has(e.target);
    const w = Math.min(3, 0.6 + Math.log2(1+(e.weight||1))*0.45);
    const deep = (zm + 1) / 2;                       // 0 远 1 近
    const fe = flowOn ? flowEdgeEnds(e) : null;
    let stroke, lw;
    if (hot){ stroke = tint(hlColor, 0.30 + 0.55*deep); lw = w * 1.7; }
    else if (hl){ stroke = e.family ? `rgba(255,209,102,${0.05 + 0.10*deep})` : `rgba(120,150,190,${0.04 + 0.08*deep})`; lw = w * 0.9; }
    else if (fe){ stroke = e.family ? 'rgba(255,209,102,.10)' : 'rgba(120,150,190,.09)'; lw = w * 0.8; }
    else { stroke = e.family ? `rgba(255,209,102,${0.12 + 0.28*deep})` : `rgba(120,150,190,${0.08 + 0.18*deep})`; lw = w; }
    ctx.strokeStyle = stroke; ctx.lineWidth = lw;
    ctx.beginPath(); ctx.moveTo(a.x, a.y); ctx.lineTo(b.x, b.y); ctx.stroke();

    // 确定性钻探（手机号/身份证 → 唯一标识）在三维里同样带箭头和流动光粒
    if (fe){
      const pa = P.get(fe.from.id), pb = P.get(fe.to.id);
      if (pa && pb){
        drawFlowEdge({x: pa.x, y: pa.y, hits: fe.from.hits || 1},
                     {x: pb.x, y: pb.y, hits: fe.to.hits || 1, kind: fe.to.kind}, w, hot);
      }
    }
  }

  // 源节点光环：光粒从这里出发，三维里同样有
  if (flowOn && state.seedId && P.has(state.seedId)){
    const s = state.nodes.get(state.seedId), sp = P.get(state.seedId);
    if (s && sp) drawFlowSource(sp.x, sp.y, radius(s) * Math.min(1.5, sp.sc),
                                (KIND[s.kind]||{}).color || '#7fd4ff');
  }

  const ordered = nodes.slice().sort((a, b) => P.get(a.id).z - P.get(b.id).z);
  if (hl && hl.size <= 80){
    for (const n of ordered){
      if (!hl.has(n.id)) continue;
      const p = P.get(n.id);
      drawHalo(p.x, p.y, radius(n) * Math.min(1.5, p.sc), (KIND[n.kind]||{}).color || '#888', n.id === hoverNode.id);
    }
  }
  for (const n of ordered){
    const p = P.get(n.id);
    const deep = (p.z + 1) / 2;
    const r = radius(n) * Math.min(1.5, p.sc);
    const glow = !hl ? 0 : (n.id === hoverNode.id ? 2 : (hl.has(n.id) ? 1 : 0));
    drawIcon(n.kind, p.x, p.y, r, state.selected === n.id, glow, !!hl && !glow,
             n.kind === 'idcard' ? idSex(n.label) : null, 0.45 + 0.55*deep);
    if (state.reveal.has(n.id)) drawOffShapeRing(p.x, p.y, r);
  }

  // 标签：近侧、种子、选中和悬停的才画，否则整颗球糊成一片文字
  const boxes = [];
  const byNear = nodes.slice().sort((a, b) => P.get(b.id).z - P.get(a.id).z);
  for (const n of byNear){
    const p = P.get(n.id);
    const sel = state.selected === n.id;
    const must = sel || state.hover === n.id || n.id === state.seedId;
    if (!must && p.z < -0.02) continue;
    const r = radius(n) * Math.min(1.5, p.sc);
    ctx.font = (sel ? '600 ' : '') + '11px -apple-system,PingFang SC,sans-serif';
    const lines = labelLines(n, 11);
    ctx.textAlign = 'center'; ctx.textBaseline = 'top';
    const tw = Math.max.apply(null, lines.map(t => ctx.measureText(t).width));
    const lh = 13, th = lines.length * lh - 2;
    let x0 = p.x - tw/2 - 3;
    x0 = Math.max(6, Math.min(W - tw - 12, x0));
    const box = [x0, p.y + r*1.05 + 3, tw + 6, th + 2];
    if (!must && boxes.some(b => !(box[0] > b[0]+b[2] || box[0]+box[2] < b[0] || box[1] > b[1]+b[3] || box[1]+box[3] < b[1]))) continue;
    boxes.push(box);
    const deep = (p.z + 1) / 2;
    const dimLabel = hl && !hl.has(n.id);
    ctx.fillStyle = `rgba(8,12,18,${0.35 + 0.37*deep})`;
    ctx.fillRect(box[0], box[1], box[2], box[3]);
    ctx.fillStyle = sel ? '#ffffff' : '#dbe7f3';
    ctx.globalAlpha = dimLabel ? 0.45 : 0.55 + 0.45*deep;
    lines.forEach((t, i) => ctx.fillText(t, box[0] + 3 + tw/2, box[1] + 1 + i*lh));
    ctx.globalAlpha = 1;
  }

  // 可展开角标：只给近侧和种子画，远侧那颗球上的角标本来就看不清，只会糊成一片黄点
  for (const n of ordered){
    const p = P.get(n.id);
    const hidden = Math.max(0, (n.deg||0) - (n.childrenShown||0));
    const nearSide = p.z > -0.10 || n.id === state.seedId || state.selected === n.id;
    if (nearSide && n.hasMore && hidden >= 2){
      const r = radius(n) * Math.min(1.5, p.sc);
      const bx = p.x + r*1.05, by = p.y - r*1.05;
      ctx.beginPath(); ctx.arc(bx, by, 8, 0, 7);
      ctx.fillStyle = 'rgba(255,209,102,.92)'; ctx.fill();
      ctx.fillStyle = '#20160a'; ctx.font = '600 9px sans-serif';
      ctx.textAlign = 'center'; ctx.textBaseline = 'middle';
      ctx.fillText(hidden > 999 ? '999+' : String(hidden), bx, by + 0.5);
    }
  }

  document.getElementById('zoomhud').textContent =
    `节点 ${nodes.length} · 边 ${es.length} · 三维球 · ${Math.round(state.r3.zoom*100)}%`;
}

function setMode3D(on){
  state.mode = on ? '3d' : '2d';
  state.rot = null;
  const b = document.getElementById('mode3d');
  if (b) b.classList.toggle('on', on);
  closeCtx();
  if (on) ensureSphere();
  draw();
  if (!on) fitView();
  flash(on ? t('3d.on') : t('3d.off'));
}

/* ---------- 绘制 ---------- */
function radius(n){
  // 最小半径抬一点，缩到 100% 时图标内部细节也能看清
  return 9 + Math.min(13, Math.log2(1 + (n.hits||1)) * 2.2);
}

const KIND_KEY = 'pii.kinds', STRICT_KEY = 'pii.strict';
function loadViewPrefs(){
  try {
    const v = JSON.parse(localStorage.getItem(KIND_KEY) || 'null');
    if (Array.isArray(v)) state.kinds = new Set(v.filter(k => KIND[k]));
    const s = localStorage.getItem(STRICT_KEY);
    if (s !== null) state.strict = s === '1';
  } catch (e) { /* 隐私模式下 localStorage 不可用，用默认值 */ }
}
function saveViewPrefs(){
  try {
    localStorage.setItem(KIND_KEY, JSON.stringify([...state.kinds]));
    localStorage.setItem(STRICT_KEY, state.strict ? '1' : '0');
  } catch (e) {}
}
function kindParam(){
  return [...state.kinds].join(',');
}

/* ---------- 形态校验：节点得"像那么回事"才画 ---------- */
/* 行政区划表由 region.js 提供（省 P / 市 C / 区县 D，代码即键）。
   region.js 在本脚本之后才加载，所以这里必须延迟取，不能提前存一份。 */
function regionTable(){
  return (typeof window !== 'undefined' && window.REGION) || {P:{},C:{},D:{}};
}

/* 身份证前 6 位 → 归属地 */
function regionOf(code6){
  const R = regionTable(), P = R.P || {}, C = R.C || {}, D = R.D || {};
  const p = P[code6.slice(0,2)] || '';
  let c = C[code6.slice(0,4)] || '';
  if (c === '市辖区' || c === '县' || c === '省直辖县级行政区划' || c === p) c = '';
  return [p, c, D[code6] || ''].filter(Boolean).join(' ');
}

function idChecksumOk(s){
  const w = [7,9,10,5,8,4,2,1,6,3,7,9,10,5,8,4,2], code = '10X98765432';
  let sum = 0;
  for (let i = 0; i < 17; i++) sum += (+s[i]) * w[i];
  return code[sum % 11] === s[17].toUpperCase();
}

/* 身份证的结构是否说得通：生日真实、年龄 0~100 岁。
   出生段全是 0（51010400000000012X 这类占位值）在这里必然出局 ——
   new Date(0, ...) 的年份是 1900，跟解析出来的 0 对不上。
   老库里混进的 51010000000000、000000000000000000 这些号全被挡掉。
   只认 18 位：节点标签是 15 位老号时，与「身份证整串显示」的画法对不上，历来不画。 */
function idInfo(label){
  const s = String(label || '');
  if (!/^[0-9]{17}[0-9Xx]$/.test(s)) return null;
  const y = +s.slice(6,10), m = +s.slice(10,12), d = +s.slice(12,14);
  if (y < 1900) return null;                 // 0000 / 00YY 这类出生年
  const dt = new Date(y, m-1, d);
  if (dt.getFullYear() !== y || dt.getMonth() !== m-1 || dt.getDate() !== d) return null;
  const now = new Date();
  let age = now.getFullYear() - y;
  if (now.getMonth()+1 < m || (now.getMonth()+1 === m && now.getDate() < d)) age--;
  if (age < 0 || age > 100) return null;
  return {y, m, d, age, region: regionOf(s.slice(0,6)), ok: idChecksumOk(s)};
}

/* 身份证第 17 位（18 位号）或最后一位（15 位号）奇数为男、偶数为女 */
function idSex(label){
  const s = String(label || '');
  if (/^[0-9]{17}[0-9Xx]$/.test(s)) return (+s[16] % 2) ? 'male' : 'female';
  if (/^[0-9]{15}$/.test(s)) return (+s[14] % 2) ? 'male' : 'female';
  return null;
}
const SEX_ICON = { male: '♂', female: '♀' };
const SEX_COLOR = { male: '#5aa9ff', female: '#ff8fc7' };

/* ---------- 性别 / 年龄范围 / 身份证归属地筛选 ----------
   筛选条件会随查询/展开/详情请求发到后台：由后台把性别、年龄（出生日期区间）、
   归属地合成一条身份证正则，在字典里扫描过滤；不满足条件的身份证不会返回给浏览器，
   前端不再拿数据自己判断年龄和性别（idSex / idInfo 只用于展示）。
   姓名/经办人节点由后台按是否连着符合条件的身份证联动保留。 */
const FILTER_KEY = 'pii.filter';
/* 归属地关键词：逗号 / 顿号 / 分号 / 空格 都算分隔符，去掉空串 */
function regionTokens(){
  return String(state.filterRegion || '').split(/[,，、;；\s]+/).map(s => s.trim()).filter(Boolean);
}
function loadFilterPrefs(){
  try{
    const v = JSON.parse(localStorage.getItem(FILTER_KEY) || 'null');
    if (v){
      state.filterSex = v.sex === 'male' || v.sex === 'female' ? v.sex : null;
      const okAge = x => (typeof x === 'number' && x >= 0 && x <= 150) ? Math.round(x) : null;
      state.filterMinAge = okAge(v.minAge) ?? 15;
      state.filterMaxAge = okAge(v.maxAge) ?? 25;
      // 老版本没有 ageOn 字段：当时填了年龄就等于启用了过滤，这里顺延成勾选态
      state.filterAgeOn = typeof v.ageOn === 'boolean'
        ? v.ageOn
        : (v.minAge != null || v.maxAge != null);
      state.filterRegion = typeof v.region === 'string' ? v.region : '';
    }
  }catch(e){ /* 隐私模式下 localStorage 不可用，用默认值（年龄 15~25、未勾选） */ }
}
function saveFilterPrefs(){
  try{
    localStorage.setItem(FILTER_KEY, JSON.stringify({
      sex: state.filterSex || null,
      ageOn: !!state.filterAgeOn,
      minAge: state.filterMinAge ?? null,
      maxAge: state.filterMaxAge ?? null,
      region: state.filterRegion || '',
    }));
  }catch(e){}
}
function ageFilterOn(){ return !!state.filterAgeOn && (state.filterMinAge != null || state.filterMaxAge != null); }
function filterActive(){
  return !!state.filterSex || ageFilterOn() || regionTokens().length > 0;
}
/* 拼到 /api/graph、/api/node 上的筛选查询参数：后台据此合成身份证正则 */
function filterQueryParams(){
  const parts = [];
  if (state.filterSex) parts.push('sex=' + encodeURIComponent(state.filterSex));
  if (ageFilterOn()){
    if (state.filterMinAge != null) parts.push('ageMin=' + encodeURIComponent(state.filterMinAge));
    if (state.filterMaxAge != null) parts.push('ageMax=' + encodeURIComponent(state.filterMaxAge));
  }
  const toks = regionTokens();
  if (toks.length) parts.push('region=' + encodeURIComponent(toks.join(',')));
  return parts.length ? '&' + parts.join('&') : '';
}

/* 电话：11 位必须是 1[3-9] 开头的手机号；座机必须区号 + 7/8 位号码 */
function phoneKind(label){
  const s = String(label || '');
  if (/^1[3-9][0-9]{9}$/.test(s)) return 'mobile';
  if (/^[48]00[0-9]{6,9}$/.test(s)) return 'service';
  // 座机：区号只能是 010 / 02x / 0[3-9]xx，号码 7~8 位、不以 0 开头、不是全同位
  const m = s.match(/^0(10|2[0-9]|[3-9][0-9]{2})([0-9]{7,8})$/);
  if (!m) return null;
  const num = m[2];
  if (num[0] === '0' || /^(\d)\1+$/.test(num)) return null;
  return 'landline';
}

/* 一个节点"真的画出来"要满足：类型开着且形态过关，并且还连着别的可见节点。
   后者专治这种情况——某条地址只挂在一个座机上，座机按"只画手机"被挡掉后，
   地址就变成一个孤零零的点，看不出它为什么在那儿。种子节点不受这条限制。 */
let _degKey = '', _degMap = new Map();
function visibleDegree(){
  const key = state.gen + '|' + [...state.kinds].sort().join(',') + '|' + (state.strict ? 1 : 0);
  if (key === _degKey) return _degMap;
  const deg = new Map();
  for (const e of state.edges){
    const a = state.nodes.get(e.source), b = state.nodes.get(e.target);
    if (!a || !b || !visible(a) || !visible(b)) continue;
    deg.set(e.source, (deg.get(e.source)||0) + 1);
    deg.set(e.target, (deg.get(e.target)||0) + 1);
  }
  _degKey = key; _degMap = deg;
  return deg;
}
function shown(n){
  if (!visible(n)) return false;
  if (n.level === 0) return true;
  return (visibleDegree().get(n.id) || 0) > 0;
}

/* 姓名：汉字（可带间隔号），或「汉字 + 末尾 1~2 位重名序号」，或纯外文名。
   C1010251006363 这种编码不是人。 */
function namePlausible(label){
  const s = String(label || '');
  // 带数字的一律不画：`张2599` 这种多半是导出时的重名序号，不是名字的一部分。
  // 库里仍然单独存着（不然会把几十个人合成一个），只是不上图。
  if (/[0-9０-９]/.test(s)) return false;
  if (/^[\u3400-\u9FFF·]{1,12}$/.test(s)) return true;
  if (/^[A-Za-z][A-Za-z .'-]{1,39}$/.test(s)) return true;
  return false;
}

function pad2(x){ return String(x).padStart(2,'0'); }

/* 悬停/详情里的一行"这个人是谁"：身份证给归属地 + 生日 + 年龄 */
function shapeNote(n){
  const l = n.label || '';
  if (n.kind === 'idcard'){
    const i = idInfo(l);
    if (!i) return `<br><span style="color:#ff8b8b">${t('shape.notIdForm')}</span>`;
    const sx = idSex(l);
    const sexLine = sx ? `<span style="color:${SEX_COLOR[sx]}">${SEX_ICON[sx]} ${t(sx === 'male' ? 'd.sexMale' : 'd.sexFemale')}</span> · ` : '';
    return `<br><span style="color:#9fb3c8">${sexLine}📍 ${esc(i.region || t('shape.regionUnknown'))}</span>`
      + `<br><span style="color:#9fb3c8">${i.y}-${pad2(i.m)}-${pad2(i.d)} · ${t('shape.age', {age: i.age})}${i.ok ? '' : t('shape.checksumBad')}</span>`;
  }
  if (n.kind === 'phone') return phoneKind(l) ? '' : `<br><span style="color:#ff8b8b">${t('shape.phoneForm')}</span>`;
  if ((n.kind === 'name' || n.kind === 'agent') && !namePlausible(l))
    return `<br><span style="color:#ff8b8b">${t('shape.nameForm')}</span>`;
  return '';
}

/* 形态规则：这个类型的值长成这样才算数（姓名不带数字 / 电话必须是手机 /
   身份证必须生日说得通 / 邮编、地址在严格模式下还要过关）。
   抽成独立函数，是为了能回答「这个节点明明有 2 个邻居，为什么图上空的」——
   详情/提示里要按同一条规则把被挡掉的邻居列出来。 */
function shapeOK(kind, label, level){
  const l = String(label || '');
  if ((kind === 'name' || kind === 'agent') && !namePlausible(l)) return false;
  if (kind === 'phone') return (level || 0) === 0 || phoneKind(l) === 'mobile';
  if (kind === 'idcard') return !!idInfo(l);
  if (!state.strict) return true;
  if (kind === 'postal') return /^[1-8][0-9]{5}$/.test(l) && !/^(\d)\1{5}$/.test(l);
  if (kind === 'address') return l.length >= 4;
  return true;
}

/* 为什么这个邻居没被画出来：给详情面板和提示条用的短句 */
function shapeReason(kind, label){
  if (kind === 'phone') return /^\d{7,8}$/.test(String(label||'')) ? t('shape.notMobile') : t('shape.notMobileStrict');
  if (kind === 'idcard') return t('shape.notId');
  if (kind === 'name' || kind === 'agent') return t('shape.nameDigits');
  return t('shape.other');
}

function visible(n){
  // 用户对这个节点点了「形态外的也画出来」：按人头放行一次
  if (state.reveal.has(n.id)) return true;
  // 性别/年龄/归属地已由后台按合成正则过滤，这里不再在浏览器里判断
  if (!shapeOK(n.kind, n.label, n.level)) return false;
  if (n.level === 0) return true;   // 种子节点永远显示
  if (!state.kinds.has(n.kind)) return false;
  return true;
}

/* 性别徽标用系统 emoji 字体里的 ♂ / ♀ 字形 */
const EMOJI_FONT = '"Apple Color Emoji","Segoe UI Emoji","Noto Color Emoji","EmojiOne Color",sans-serif';

// 图标的半高（用于标签避让、+N 角标、点击命中）
function extentOf(kind, r){ return r * 0.98; }

/* 形态外的邻居（用户主动放行才画）：虚线圈标记，
   和正常数据区分开——它是"为了让你看见才画"，不是"合规数据" */
function drawOffShapeRing(x, y, r){
  ctx.save();
  ctx.beginPath();
  ctx.arc(x, y, r * 1.5, 0, 7);
  ctx.setLineDash([3, 3]);
  ctx.strokeStyle = 'rgba(255,209,102,.8)';
  ctx.lineWidth = 1.4;
  ctx.stroke();
  ctx.restore();
}

function drawIcon(kind, x, y, r, sel, glow, dim, sex, depth){
  const c = (KIND[kind]||{}).color || '#888';
  const D = depth === undefined ? 1 : depth;   // 三维视图里按前后调不透明度
  // 直径跟着记录数走，外面留一圈很淡的同色底，密集时也能看出体量差异
  const size = r * 1.62;
  ctx.beginPath(); ctx.arc(x, y, size*0.62, 0, 7);
  ctx.fillStyle = c; ctx.globalAlpha = (sel ? 0.26 : 0.13) * D; ctx.fill(); ctx.globalAlpha = 1;
  if (sel){
    ctx.beginPath(); ctx.arc(x, y, size*0.62, 0, 7);
    ctx.strokeStyle = '#ffffff'; ctx.lineWidth = 2; ctx.stroke();
  }
  // glow: 1 = 悬停节点的 1 层邻居, 2 = 悬停节点本身
  if (glow){
    ctx.save();
    ctx.shadowColor = tint(c, 0.95);
    ctx.shadowBlur = glow === 2 ? 22 : 13;
    ctx.beginPath(); ctx.arc(x, y, size*0.62, 0, 7);
    ctx.strokeStyle = tint(c, glow === 2 ? 0.98 : 0.72);
    ctx.lineWidth = glow === 2 ? 2.6 : 1.8;
    ctx.stroke();
    ctx.restore();
  }
  if (dim || D < 1) ctx.globalAlpha = (dim ? 0.30 : 1) * D;
  drawIconArt(kind, x, y, size*1.2);
  ctx.globalAlpha = 1;
  // 身份证右上角挂一个 ♂ / ♀，一眼看出男女（和右下角的 +N 角标错开）
  if (kind === 'idcard' && SEX_ICON[sex]){
    const bx = x - r*1.22, by = y - r*1.02, br = Math.max(6.4, r*0.46);
    ctx.beginPath(); ctx.arc(bx, by, br, 0, 7);
    ctx.fillStyle = SEX_COLOR[sex]; ctx.fill();
    ctx.strokeStyle = 'rgba(10,16,24,.55)'; ctx.lineWidth = 1; ctx.stroke();
    ctx.fillStyle = '#0b1220';
    ctx.font = `700 ${Math.round(br*1.5)}px ${EMOJI_FONT}`;
    ctx.textAlign = 'center'; ctx.textBaseline = 'middle';
    ctx.fillText(SEX_ICON[sex], bx, by + br*0.06);
  }
}

/* ---------- 1 层邻接：悬停高亮 / 拖动带邻居 ---------- */
// 图每次重建（查询、展开、清空）都会 bump state.gen，缓存随之失效
function neighborsOf(id){
  if (nbrCache.key === id && nbrCache.gen === state.gen) return nbrCache.set;
  const set = new Set([id]);
  for (const e of state.edges){
    if (e.source === id) set.add(e.target);
    else if (e.target === id) set.add(e.source);
  }
  nbrCache = {key:id, gen:state.gen, set};
  return set;
}
let nbrCache = {key:null, gen:-1, set:null};

// '#4f8cff' -> 'rgba(79,140,255,.4)'，非 hex 原样返回
function tint(c, a){
  c = String(c || '#888888');
  if (c[0] !== '#') return c;
  let h = c.slice(1);
  if (h.length === 3) h = h.split('').map(x=>x+x).join('');
  if (h.length !== 6) return c;
  const v = parseInt(h, 16);
  return `rgba(${(v>>16)&255},${(v>>8)&255},${v&255},${a})`;
}

/* ---------- 根 → 唯一标识 的箭头 + 流动线 ---------- */
const DETERMINISTIC = new Set(['phone', 'idcard']);   // 能当「确定性钻探」起点的节点
const FLOW_KINDS = new Set(['idcard', 'phone', 'address']);
const FLOW_COLOR = { idcard: '#d07bff', phone: '#ff8a8a', address: '#6fd3ff' };
// 每帧清一次：同一个目标节点只画一圈"抵达光"，多条边指向它时不叠加
let _flowRingSeen = new Set();

// 只有"查的是手机号 / 身份证"这种唯一标识时才有钻探方向可讲
/* 从根往外数「第几层」，只在画出来的节点上走。
   流动箭头靠它判方向：谁离根近谁当起点，所以第 2、3 层的连线也能带箭头。 */
let _depKey = '', _depMap = null;
function flowDepths(){
  const key = state.gen + '|' + [...state.kinds].sort().join(',') + '|' + (state.strict ? 1 : 0);
  if (key === _depKey) return _depMap;
  const d = new Map();
  if (state.seedId && state.nodes.has(state.seedId)){
    d.set(state.seedId, 0);
    const q = [state.seedId];
    for (let i = 0; i < q.length; i++){
      const id = q[i], dep = d.get(id) + 1;
      for (const e of state.edges){
        const o = e.source === id ? e.target : (e.target === id ? e.source : null);
        if (o === null || d.has(o)) continue;
        const m = state.nodes.get(o);
        if (!m || !shown(m)) continue;
        d.set(o, dep);
        q.push(o);
      }
    }
  }
  _depKey = key; _depMap = d;
  return d;
}

/* 一条边画不画成「确定性钻探」：起点（离根近的那头）是查询主节点，或者是手机号/身份证，
   终点必须是唯一性节点（身份证 / 手机 / 门牌地址）。
   于是「主节点 → 手机号 → 身份证 → 别处的手机号 → ……」每一段都带光粒，第 1 层带，第 N 层也带。 */
function flowEdgeEnds(e){
  const fd = flowDepths();
  if (!fd || fd.size < 2) return null;
  const da = fd.get(e.source), db = fd.get(e.target);
  if (da === undefined || db === undefined || da === db) return null;
  const a = state.nodes.get(e.source), b = state.nodes.get(e.target);
  if (!a || !b) return null;
  const from = da < db ? a : b, to = da < db ? b : a;
  if (!DETERMINISTIC.has(from.kind) && from.id !== state.seedId) return null;
  if (!FLOW_KINDS.has(to.kind)) return null;
  return {from, to};
}

function flowEdgeOn(){
  if (!state.seedId || !state.nodes.has(state.seedId)) return false;
  for (const e of state.edges) if (flowEdgeEnds(e)) return true;
  return false;
}

function drawFlowEdge(a, b, w, hot){
  const c = FLOW_COLOR[b.kind] || '#57c7ff';
  const ra = radius(a) + 3, rb = radius(b) + 4;
  const dx = b.x - a.x, dy = b.y - a.y;
  const len = Math.hypot(dx, dy) || 1;
  const ux = dx/len, uy = dy/len;
  const x0 = a.x + ux*ra, y0 = a.y + uy*ra;
  const tx = b.x - ux*rb, ty = b.y - uy*rb;
  const seg = Math.hypot(tx-x0, ty-y0) || 1;

  // 轨道：起点亮、接近终点变淡的渐变实线，给光粒当"跑道"，比虚线安静也更耐看
  const lg = ctx.createLinearGradient(x0, y0, tx, ty);
  lg.addColorStop(0, tint(c, hot ? 0.40 : 0.25));
  lg.addColorStop(1, tint(c, hot ? 0.13 : 0.07));
  ctx.strokeStyle = lg;
  ctx.lineWidth = Math.max(1.3, w * (hot ? 1.6 : 1.15));
  ctx.beginPath(); ctx.moveTo(x0, y0); ctx.lineTo(tx, ty); ctx.stroke();

  // 箭头：落在目标圆的边上，说明"钻探往这个方向走"
  const size = 8;
  ctx.beginPath();
  ctx.moveTo(tx, ty);
  ctx.lineTo(tx - ux*size - uy*size*0.55, ty - uy*size + ux*size*0.55);
  ctx.lineTo(tx - ux*size + uy*size*0.55, ty - uy*size - ux*size*0.55);
  ctx.closePath();
  ctx.fillStyle = tint(c, hot ? 1 : 0.92);
  ctx.fill();

  // 光粒：一串小光点从起点奔向终点，中段最亮、到边界前淡出，像被"吸"过去。
  // 位置由时间算（performance.now），不依赖 state.flow 的取模，所以不会周期性地跳一下。
  const gap = 56;
  const n = Math.max(2, Math.min(7, Math.round(seg / gap)));
  const clock = performance.now() / 1000;
  const speed = 82;                                   // px/s
  for (let i = 0; i < n; i++){
    const d = (clock * speed + i * (seg / n)) % seg;   // 距起点的像素
    const t = d / seg;
    const fade = Math.sin(Math.PI * Math.min(1, t * 1.12));   // 两端淡、中段亮
    const alpha = fade * (hot ? 0.95 : 0.72);
    const rr = 1.9 + 1.3 * (1 - Math.abs(t - 0.5) * 2);
    // 尾迹：沿来路铺三颗越来越淡的小点，像拖尾的彗星，而不是孤零零一个圆
    for (let k = 1; k <= 3; k++){
      const td = d - k * 8;
      if (td < 3) break;
      ctx.beginPath();
      ctx.arc(x0 + ux*td, y0 + uy*td, rr * (1 - k*0.2), 0, 7);
      ctx.fillStyle = tint(c, alpha * (0.16 / k));
      ctx.fill();
    }
    const px = x0 + ux*d, py = y0 + uy*d;
    // 外晕 + 本体 + 高光核心：三层小圆，比 shadowBlur 便宜得多
    ctx.beginPath(); ctx.arc(px, py, rr*2.7, 0, 7);
    ctx.fillStyle = tint(c, alpha*0.16); ctx.fill();
    ctx.beginPath(); ctx.arc(px, py, rr, 0, 7);
    ctx.fillStyle = tint(c, alpha); ctx.fill();
    ctx.beginPath(); ctx.arc(px, py, rr*0.45, 0, 7);
    ctx.fillStyle = tint('#ffffff', alpha*0.9); ctx.fill();
  }

  // 粒子抵达的那一端跟着"呼吸"一圈：每条边每帧只画一次，重复的入口不叠加
  if (b.id && !_flowRingSeen.has(b.id)){
    _flowRingSeen.add(b.id);
    const t2 = (performance.now() / 900) % 1;
    ctx.beginPath();
    ctx.arc(b.x, b.y, radius(b) + 3 + t2*9, 0, 7);
    ctx.strokeStyle = tint(c, 0.26 * (1 - t2));
    ctx.lineWidth = 1.5;
    ctx.stroke();
  }
}

/* 查询主节点像"泉眼"：三圈错相外扩的涟漪 + 一圈旋转亮弧 + 中心呼吸光 */
function drawFlowSource(x, y, r, c){
  const clock = performance.now() / 1000;
  for (let i = 0; i < 3; i++){
    const p = (clock * 0.55 + i / 3) % 1;
    ctx.beginPath();
    ctx.arc(x, y, r + 3 + p * 34, 0, 7);
    ctx.strokeStyle = tint(c, 0.34 * (1 - p) * (1 - p));
    ctx.lineWidth = 1.6;
    ctx.stroke();
  }
  const a0 = clock * 1.7;
  ctx.beginPath();
  ctx.arc(x, y, r + 9, a0, a0 + 0.85);
  ctx.strokeStyle = tint(c, 0.72);
  ctx.lineWidth = 2.4;
  ctx.stroke();
  const g = ctx.createRadialGradient(x, y, 0, x, y, r * 2.2);
  g.addColorStop(0, tint(c, 0.16 + 0.10 * Math.sin(clock * 2.6)));
  g.addColorStop(1, tint(c, 0));
  ctx.beginPath(); ctx.arc(x, y, r * 2.2, 0, 7);
  ctx.fillStyle = g; ctx.fill();
}

// 悬停高亮：节点背后的柔光，不像圆圈那么硬，密集区也能一眼挑出 1 层邻居
function drawHalo(x, y, r, c, strong){
  const R = r * 2.7;
  const g = ctx.createRadialGradient(x, y, r*0.55, x, y, R);
  g.addColorStop(0,    tint(c, strong ? 0.34 : 0.20));
  g.addColorStop(0.55, tint(c, strong ? 0.13 : 0.07));
  g.addColorStop(1,    tint(c, 0));
  ctx.beginPath(); ctx.arc(x, y, R, 0, 7);
  ctx.fillStyle = g; ctx.fill();
}

// 图例/列表里的小图标
function shapeSVG(kind, color, size){
  return iconHTML(kind, size || 13);
}

/* 空图时把搜索框放大居中（hero 模式），有查询结果后自动回到顶栏 */
function updateSearchMode(){
  const empty = state.nodes.size === 0;
  if (document.body.classList.contains('empty') !== empty) document.body.classList.toggle('empty', empty);
}

function draw(){
  updateSearchMode();
  if (state.mode === '3d') return draw3D();
  ctx.clearRect(0,0,W,H);
  _flowRingSeen = new Set();
  ctx.save();
  ctx.translate(state.view.x, state.view.y);
  ctx.scale(state.view.k, state.view.k);

  // 悬停时把它的 1 层邻接一起点亮：这是看清"这个号码还连着谁"的最快方式
  const hoverNode = state.hover && state.nodes.get(state.hover) || null;
  const hl = hoverNode ? neighborsOf(hoverNode.id) : null;
  const hlColor = hoverNode ? ((KIND[hoverNode.kind]||{}).color || '#9ec1e8') : '#9ec1e8';

  // 边
  const flowOn = flowEdgeOn();
  for (const e of state.edges){
    const a = state.nodes.get(e.source), b = state.nodes.get(e.target);
    if (!a || !b || !visible(a) || !visible(b)) continue;
    const hot = hl && hl.has(e.source) && hl.has(e.target);
    const w = Math.min(3, 0.6 + Math.log2(1+(e.weight||1))*0.45);
    // 这条边待会儿要盖一层流动虚线，底下的实线就画淡些，免得看成两条线
    const fe = flowOn ? flowEdgeEnds(e) : null;
    const willFlow = !!fe;
    let stroke, lw;
    if (hot){ stroke = tint(hlColor, 0.85); lw = w * 1.7; }
    else if (willFlow){ stroke = e.family ? 'rgba(255,209,102,.10)' : 'rgba(120,150,190,.08)'; lw = w * 0.8; }
    else if (hl){ stroke = e.family ? 'rgba(255,209,102,.16)' : 'rgba(120,150,190,.07)'; lw = w * 0.9; }
    else { stroke = e.family ? 'rgba(255,209,102,.42)' : 'rgba(120,150,190,.22)'; lw = w; }
    ctx.strokeStyle = stroke; ctx.lineWidth = lw;
    ctx.beginPath(); ctx.moveTo(a.x,a.y); ctx.lineTo(b.x,b.y); ctx.stroke();

    // 从查询主节点 / 唯一标识指向"唯一标识"（身份证 / 手机 / 门牌地址）的线：箭头说明钻探方向，
    // 光粒说明"这里还牵着更多东西"。边的 source/target 是按 id 存的，不一定是根，这里按"谁离根近"再定方向。
    if (fe) drawFlowEdge(fe.from, fe.to, w, hot);
  }

  // 源节点光环：一圈圈外扩，表示光粒从这里出发
  if (flowOn && state.seedId){
    const s = state.nodes.get(state.seedId);
    if (s) drawFlowSource(s.x, s.y, radius(s), (KIND[s.kind]||{}).color || '#7fd4ff');
  }

  // 节点：先画完所有形状，再统一画标签和角标，避免后面的节点盖住前面的文字
  const ordered = [...state.nodes.values()].filter(shown).sort((a,b)=>radius(b)-radius(a));

  // 光晕垫在最底层，免得把 emoji 糊掉；邻居太多时只留描边，省掉 shadowBlur 的开销
  if (hl && hl.size <= 80){
    for (const n of ordered){
      if (!hl.has(n.id)) continue;
      const c = (KIND[n.kind]||{}).color || '#888';
      drawHalo(n.x, n.y, radius(n), c, n.id === hoverNode.id);
    }
  }

  for (const n of ordered){
    const r = radius(n);
    const glow = !hl ? 0 : (n.id === hoverNode.id ? 2 : (hl.has(n.id) ? 1 : 0));
    drawIcon(n.kind, n.x, n.y, r, state.selected === n.id, glow, !!hl && !glow,
             n.kind === 'idcard' ? idSex(n.label) : null);
    if (state.reveal.has(n.id)) drawOffShapeRing(n.x, n.y, r);
  }


  // 标签：躲已画标签，也躲别的节点（压住超过 45% 面积就让位）
  const boxes = [];
  const nboxes = ordered.map(n=>{
    const e = Math.max(4, extentOf(n.kind, radius(n)) * 0.9);
    return {id:n.id, x:n.x-e, y:n.y-e, w:e*2, h:e*2};
  });
  const cover = (b, o) => {
    const x = Math.max(0, Math.min(b[0]+b[2], o.x+o.w) - Math.max(b[0], o.x));
    const y = Math.max(0, Math.min(b[1]+b[3], o.y+o.h) - Math.max(b[1], o.y));
    return (x*y) / Math.max(1, b[2]*b[3]);
  };
  const buried = (b, skipId) => nboxes.some(o => o.id !== skipId && cover(b, o) > 0.45);
  // 标签不能跑出画布：换算成当前视口的左右边界，超了就整体平移回来
  const wl = (-state.view.x + 6) / state.view.k;
  const wr = (W - state.view.x - 6) / state.view.k;
  const wt = (-state.view.y + 6) / state.view.k;
  const wb = (H - state.view.y - 6) / state.view.k;

  const clashAt = (box, skipId) =>
    boxes.some(b => !(box[0] > b[0]+b[2] || box[0]+box[2] < b[0] || box[1] > b[1]+b[3] || box[1]+box[3] < b[1])) ||
    buried(box, skipId);

  for (const n of ordered){
    const r = radius(n);
    const ext = extentOf(n.kind, r);
    const sel = state.selected === n.id;
    const font = (sel ? '600 ' : '') + '11px -apple-system,PingFang SC,sans-serif';
    const lines = labelLines(n, 11);
    ctx.font = font;
    ctx.textAlign = 'center'; ctx.textBaseline = 'top';
    const tw = Math.max.apply(null, lines.map(t => ctx.measureText(t).width));
    const lh = 13, th = lines.length * lh - 2;
    const forced = sel || state.hover === n.id;
    // 依次试：下 / 上 / 右 / 左，挑第一个不打架的位置
    const cands = [[0, ext+4], [0, -ext-4-th], [ext + tw/2 + 8, -th/2], [-ext - tw/2 - 8, -th/2]];
    let box = null;
    for (const [dx, dy] of cands){
      let x0 = n.x + dx - tw/2 - 3;
      if (x0 < wl) x0 = wl;
      if (x0 + tw + 6 > wr) x0 = wr - tw - 6;
      let y0 = n.y + dy - 1;
      if (y0 < wt) y0 = wt;
      if (y0 + th + 2 > wb) y0 = wb - th - 2;
      const cand = [x0, y0, tw + 6, th + 2];
      if (!clashAt(cand, n.id)){ box = cand; break; }
    }
    if (!box && forced){
      let x0 = n.x - tw/2 - 3;
      if (x0 < wl) x0 = wl;
      if (x0 + tw + 6 > wr) x0 = wr - tw - 6;
      let y0 = n.y + ext + 3;
      if (y0 < wt) y0 = wt;
      if (y0 + th + 2 > wb) y0 = wb - th - 2;
      box = [x0, y0, tw + 6, th + 2];
    }
    if (!box) continue;
    boxes.push(box);
    const dimLabel = hl && !hl.has(n.id);
    ctx.fillStyle = dimLabel ? 'rgba(8,12,18,.38)' : 'rgba(8,12,18,.72)';
    ctx.fillRect(box[0], box[1], box[2], box[3]);
    ctx.fillStyle = sel ? '#ffffff' : '#dbe7f3';
    if (dimLabel) ctx.globalAlpha = 0.45;
    lines.forEach((t, i) => ctx.fillText(t, box[0] + 3 + tw/2, box[1] + 1 + i*lh));
    ctx.globalAlpha = 1;
  }

  // 可展开角标最上层
  for (const n of ordered){
    const r = radius(n);
    const hidden = Math.max(0, (n.deg||0) - (n.childrenShown||0));
    if (n.hasMore && hidden >= 2){
      const bx = n.x + r*1.05, by = n.y - r*1.05;
      ctx.beginPath(); ctx.arc(bx, by, 8, 0, 7);
      ctx.fillStyle = 'rgba(255,209,102,.92)'; ctx.fill();
      ctx.fillStyle = '#20160a'; ctx.font = '600 9px sans-serif';
      ctx.textAlign='center'; ctx.textBaseline='middle';
      ctx.fillText(hidden > 999 ? '999+' : String(hidden), bx, by+0.5);
    }
  }
  ctx.restore();

  // 计数只算「真的画出来了」的：图上只有 1 个点、HUD 写 3 个节点会让人以为丢了数据
  const hc = hudCounts();
  document.getElementById('zoomhud').textContent =
    `节点 ${hc.n} · 边 ${hc.e} · ${Math.round(state.view.k*100)}%`;
}

/* HUD 的「节点 / 边」用可见口径，并且跟着 visibleDegree 的缓存一起失效——
   拖动时每帧都算一遍正则会被大图拖慢 */
let _hudKey = '', _hud = { n: 0, e: 0 };
function hudCounts(){
  const deg = visibleDegree();
  const key = _degKey + '|r' + state.reveal.size;
  if (key === _hudKey) return _hud;
  let n = 0, e = 0;
  for (const x of state.nodes.values()){
    if (!visible(x)) continue;
    if (x.level === 0 || (deg.get(x.id) || 0) > 0) n++;
  }
  for (const ed of state.edges){
    const a = state.nodes.get(ed.source), b = state.nodes.get(ed.target);
    if (!a || !b || !visible(a) || !visible(b)) continue;
    e++;
  }
  _hudKey = key; _hud = { n, e };
  return _hud;
}

/* 地址太长，一行塞不下也看不清门牌号，所以按「约 11 个汉字宽」折行，最多 3 行；
   数字/字母连在一起（401、11-401、A303）当成一个整体，不从中间劈开。 */
function labelLines(n, fontPx){
  const t = n.label || '';
  const tail = '·' + fmt(n.hits);
  if (n.kind !== 'address') return [shortLabel(n)];
  const fs = fontPx || 11;
  const cjk = fs;                       // 汉字在当前字号下大约就是一个字号宽
  const maxW = cjk * 11;                // 一行约 11 个汉字
  ctx.font = `${fs}px -apple-system,PingFang SC,sans-serif`;
  const toks = [];
  for (let i = 0; i < t.length; ){
    const ascii = /[0-9A-Za-z\-_.]/.test(t[i]);
    if (ascii){ let j = i; while (j < t.length && /[0-9A-Za-z\-_.]/.test(t[j])) j++; toks.push(t.slice(i,j)); i = j; }
    else { toks.push(t[i]); i++; }
  }
  const lines = [];
  let cur = '';
  for (const tk of toks){
    const next = cur + tk;
    if (ctx.measureText(next).width > maxW && cur){ lines.push(cur); cur = tk; }
    else cur = next;
  }
  if (cur) lines.push(cur);
  if (lines.length <= 3){ lines[lines.length-1] += tail; return lines; }
  lines.length = 3;
  lines[2] = lines[2].slice(0, Math.max(1, lines[2].length - 1)) + '…' + tail;
  return lines;
}

function shortLabel(n){
  const t = n.label || '';
  // 身份证是定长 18 位，截断后只剩前 12 位、认不出是谁，所以整串显示；其余按 12 字收口
  const lim = n.kind === 'idcard' ? 18 : 12;   // 身份证 18 位整串；15 位老号本来就短
  const shown = t.length > lim ? t.slice(0,lim)+'…' : t;
  return `${shown}·${fmt(n.hits)}`;
}
function fmt(n){
  n = n||0;
  if (n >= 1e8) return (n/1e8).toFixed(1)+'亿';
  if (n >= 1e4) return (n/1e4).toFixed(1)+'万';
  return String(n);
}

/* ---------- 数据合并 ---------- */
/* 同一实体在不同段 / 不同展开层级 / 不同字段类型下可能拿到不同节点 ID。
   界面统一按「节点文本」认定身份：只要数据相同就认为是同一个节点（不再区分类型），
   避免同一个身份证号、同名/同址等重复显示成多个节点。 */
function normNodeLabel(label){
  let s = String(label == null ? '' : label).normalize('NFKC').replace(/\s+/g, ' ').trim();
  // 身份证末位大小写 x / X 视为同一个值
  if (/^\d{17}[\dxX]$/.test(s)) s = s.slice(0, 17) + 'X';
  return s;
}
function nodeKey(n){
  return normNodeLabel(n && n.label);
}
function canonicalIdFor(kind, label, fallback){
  const k = nodeKey({kind, label});
  for (const n of state.nodes.values()){
    if (nodeKey(n) === k) return n.id;
  }
  return fallback;
}

// rootId：这次合并的根节点（展开时传被展开的节点）。子图里的 level 是「相对根的深度」，
// 展开第 1 层节点时它的孩子要落到第 2 层，而不是跟着子图重新从 0 开始数。
function mergeGraph(g, rootId){
  state.gen++;
  const rootOld = rootId ? state.nodes.get(rootId) : null;
  const base = rootOld ? (rootOld.level || 0) : 0;
  const lvlOf = n => (n.level || 0) + base;

  // 先把所有返回节点按身份归并成同一个 ID：已在图上的优先保留原 ID；
  // 同一批里的重复节点选 level 最低、命中数最大的那个当代表。
  const keyId = new Map();
  for (const n of state.nodes.values()){
    const k = nodeKey(n);
    if (!keyId.has(k)) keyId.set(k, n.id);
  }
  const order = [...g.nodes].sort((a, b) =>
    (a.level || 0) - (b.level || 0) || (b.hits || 0) - (a.hits || 0));
  const alias = new Map();
  for (const n of order){
    if (n.id == null) continue;
    const k = nodeKey(n);
    let cid = keyId.get(k);
    if (cid == null){ cid = n.id; keyId.set(k, cid); }
    alias.set(n.id, cid);
  }
  const canon = id => alias.has(id) ? alias.get(id) : id;
  const edges = (g.edges || []).map(e => ({
    ...e, source: canon(e.source), target: canon(e.target)
  })).filter(e => e.source !== e.target);

  const parentOf = new Map();
  for (const e of edges){
    if (state.nodes.has(e.source) && !state.nodes.has(e.target)) parentOf.set(e.target, e.source);
    else if (state.nodes.has(e.target) && !state.nodes.has(e.source)) parentOf.set(e.source, e.target);
  }
  // 落位：每个父节点下面已经有几个孩子，就从第几个槽位往后排。
  // 槽位决定"第几圈 + 圈上的角度"，一圈满了自动往外开圈，所以孩子再多也不会挤在一条线上。
  const childSeen = new Map();      // parent id → 本轮已经处理过的孩子数
  const baseSlots = new Map();      // parent id → 已存在孩子的数量（新孩子接着往后排）
  const kidAngle  = new Map();      // parent id → 这一圈起始角度（父节点之间错开，不排成一条直线）
  const slotsOf = pid => {
    if (!baseSlots.has(pid)){
      const p = state.nodes.get(pid);
      const lv = p ? (p.level||0) : 0;
      let cnt = 0;
      for (const e of state.edges){
        const other = e.source === pid ? e.target : (e.target === pid ? e.source : null);
        if (other === null) continue;
        const m = state.nodes.get(other);
        if (m && (m.level||0) > lv) cnt++;
      }
      baseSlots.set(pid, cnt);
      kidAngle.set(pid, Math.random() * Math.PI * 2);
    }
    return baseSlots.get(pid);
  };
  // 初次查询时整张图都是新的：没有"已存在的端点"可当父节点，
  // 就统一挂到 level 0 的种子下面，同样按圈排，避免首屏一圈全叠在一起
  const hubRaw = g.nodes.find(n => (n.level||0) === 0) || null;
  const hubId = hubRaw ? canon(hubRaw.id) : null;
  const done = new Set();
  for (const n of order){
    const cid = canon(n.id);
    if (done.has(cid)){
      const old = state.nodes.get(cid);
      if (old){
        old.hits = Math.max(old.hits || 0, n.hits || 0);
        old.deg = Math.max(old.deg || 0, n.deg || 0);
        if (n.deg_by_kind) old.degByKind = n.deg_by_kind;
        old.childrenShown = Math.max(old.childrenShown||0, n.children_shown||0);
        old.hasMore = old.hasMore || !!n.has_more;
        old.expanded = old.expanded || !!n.children_shown;
      }
      continue;
    }
    done.add(cid);
    const nn = { ...n, id: cid };
    const old = state.nodes.get(cid);
    if (old){
      old.hits = nn.hits; old.deg = nn.deg; old.degByKind = nn.deg_by_kind;
      old.childrenShown = Math.max(old.childrenShown||0, nn.children_shown||0);
      old.hasMore = nn.has_more;
      old.level = Math.min(old.level ?? 99, lvlOf(nn));
      old.expanded = old.expanded || !!nn.children_shown;
    } else {
      const pid = parentOf.get(cid);
      let p = pid ? state.nodes.get(pid) : null;
      if (!p && hubId != null && hubId !== cid && (nn.level||0) > 0) p = state.nodes.get(hubId) || null;
      const bx = p ? p.x : W/2, by = p ? p.y : H/2;
      let ang, rad = 0;
      if (p){
        const i = slotsOf(p.id) + (childSeen.get(p.id) || 0);
        childSeen.set(p.id, (childSeen.get(p.id) || 0) + 1);
        const slot = ringSlot(i);
        rad = slot.r * (0.97 + Math.random()*0.06);
        // 圈上均分，再按父节点各自错开一个角度；一圈里稍微加点抖动，避免机器感
        ang = kidAngle.get(p.id) + (slot.i + 0.5) / slot.cap * Math.PI * 2 + (Math.random()-0.5)*0.10;
      } else {
        // 种子（没有父节点的那一个）就放正中间
        ang = Math.random()*Math.PI*2;
        rad = (hubId != null && hubId === cid) ? 0 : 100 + Math.random()*40;
      }
      state.nodes.set(cid, {
        id: cid, kind: nn.kind, label: nn.label, hits: nn.hits, deg: nn.deg,
        degByKind: nn.deg_by_kind, level: lvlOf(nn), childrenShown: nn.children_shown||0,
        hasMore: nn.has_more, expanded: false, match: nn.match||'exact',
        homeR: rad,                       // 力学里这条父子边该拉多长
        x: bx + Math.cos(ang)*rad, y: by + Math.sin(ang)*rad, vx:0, vy:0
      });
    }
  }
  for (const e of edges){
    if (!state.nodes.has(e.source) || !state.nodes.has(e.target)) continue;
    const key = e.source < e.target ? e.source+'|'+e.target : e.target+'|'+e.source;
    if (state.edgeSet.has(key)) {
      const ex = state.edges.find(x => (x.source<x.target?x.source+'|'+x.target:x.target+'|'+x.source) === key);
      if (ex) ex.weight = Math.max(ex.weight, e.weight);
      continue;
    }
    state.edgeSet.add(key);
    state.edges.push({source:e.source, target:e.target, weight:e.weight, family:e.family});
  }
  document.getElementById('hint').style.display = state.nodes.size ? 'none' : 'block';
}

/* ---------- API ---------- */
async function api(path){
  const r = await fetch(path);
  if (r.status === 401){ showLogin(); throw new Error(t('err.unauthorized')); }
  if (!r.ok){
    const txt = await r.text();
    let msg = txt;
    try{ const j = JSON.parse(txt); if (j && j.error) msg = j.error; }catch(e){}
    throw new Error(msg);
  }
  return r.json();
}

/* POST / DELETE：统一处理 JSON 与错误信息 */
async function jpost(path, body, method){
  const r = await fetch(path, {
    method: method || 'POST',
    headers: body ? {'content-type': 'application/json'} : undefined,
    body: body ? JSON.stringify(body) : undefined,
  });
  if (r.status === 401){ showLogin(); throw new Error(t('err.unauthorized')); }
  const d = await r.json().catch(()=>({}));
  if (!r.ok) throw new Error(d.error || t('err.requestFail', {status: r.status}));
  return d;
}

/* 清空画布与两侧面板：查询为空、查询无命中、切换库时都走这里，
   否则上一次的节点还留在 canvas 上，看起来像"查到了" */
function clearGraph(){
  state.gen++;
  state.nodes.clear();
  state.reveal.clear();
  state.edges = [];
  state.edgeSet.clear();
  state.selected = null;
  state.seedId = null;
  state.seedKind = null;
  _depKey = '';
  state.drag = null;
  state.panning = null;
  state.hover = null;
  simLeft = 0;              // 停掉残留的力导向帧，避免继续画旧数据
  autoFit = false;
  state.fitted = false;
  document.getElementById('hits').innerHTML =
    '<div style="color:var(--dim)">输入关键词开始</div>';
  document.getElementById('detail').innerHTML =
    '<div style="color:var(--dim)">点一个节点看它的统计与邻居</div>';
  document.getElementById('tip').style.display = 'none';
  document.getElementById('hint').classList.remove('low');
  document.getElementById('hint').style.display = 'block';
  document.getElementById('hint').innerHTML =
    '<b>输入姓名 / 身份证 / 电话 / 地址</b>同名多少人、关联哪些电话/地址/身份证，再逐层点开';
  document.getElementById('zoomhud').textContent =
    `节点 0 · 边 0 · ${Math.round(state.view.k*100)}%`;
  draw();
}

/* 查询词清洗：前后空格一律去掉（含全角空格、不换行空格），顺手清掉看不见的零宽字符。
   从表格里复制粘贴时最爱带这些，肉眼又看不出来，只会把人查没。 */
function cleanQuery(v){
  return String(v ?? '')
    .replace(/[\u200b-\u200d\u2060\ufeff]/g, '')
    .trim();
}

/* 查询进行中：把输入框与查询按钮锁住。结果没回来之前既不能改词，也不能再点一次 */
function setSearchBusy(on){
  state.searching = !!on;
  const box = document.getElementById('q');
  const btn = document.getElementById('go');
  if (box){ box.readOnly = !!on; box.setAttribute('aria-busy', on ? 'true' : 'false'); }
  if (btn) btn.disabled = !!on;
}

async function doSearch(raw){
  const kw = cleanQuery(raw);
  if (!kw || state.searching) return;   // 上一包结果还没回来：忽略这次提交
  const seq = ++state.qseq;      // 新查询：上一轮还没返回的请求结果据此作废
  const box = document.getElementById('q');
  if (box && box.value !== kw) box.value = kw;   // 输入框里也清掉，让人看到实际查的是什么
  state.lastQuery = kw;
  clearGraph();
  setSearchBusy(true);
  let g;
  try {
    const kp = kindParam();
    const fp = filterQueryParams();
    g = await api(`/api/graph?q=${encodeURIComponent(kw)}&depth=1&fanout=40${kp?`&kinds=${kp}`:''}${fp}`);
  } catch (e) {
    if (seq === state.qseq){
      clearGraph();
      flash(t('err.queryFail') + esc(e.message || e));
    }
    return;
  } finally {
    setSearchBusy(false);
  }
  if (seq !== state.qseq) return;      // 请求途中又查了别的：这包结果作废，别混进新图
  if (!g.nodes.length){ clearGraph(); toastEmpty(kw); return; }
  mergeGraph(g);                       // 同身份节点（姓名/经办人同名、跨段同值）在这里统一去重合并
  if (![...state.nodes.values()].some(shown)){
    const s0 = g.nodes.find(n => n.level === 0) || g.nodes[0] || {};
    const why = s0.kind === 'idcard' ? t('err.idBadBirth')
      : s0.kind === 'phone' ? t('err.phoneNotMobile')
      : t('err.nameDigits');
    clearGraph();
    toastEmpty(kw, why);
    return;
  }
  const seedRaw = g.nodes.find(n => n.level === 0) || g.nodes[0];
  const seed = state.nodes.get(canonicalIdFor(seedRaw.kind, seedRaw.label, seedRaw.id)) || seedRaw;
  // 搜索已经把中心节点的一层邻居画出来了，等于"已经拉过数据"：
  // 第一次点它就应该是收起，而不是再发一遍同样的请求
  for (const n of state.nodes.values()) if (n.level === 0) n.expanded = true;
  state.selected = seed.id;
  state.seedId = seed.id;
  state.seedKind = seed.kind;
  renderHits(seed);
  if (seed.match && seed.match !== 'exact'){
    const roots = [...state.nodes.values()].filter(n => n.level === 0).length;
    const mkey = seed.match === 'regex' ? 'f.matchedRegex' : seed.match === 'prefix' ? 'f.matchedPrefix' : 'f.matchedSub';
    flash(t(mkey, {n: roots, kw}));
  }
  layout();
  loadDetail(seed.id);
  explainLonely(seed);
}

/* 种子节点「有关联节点，但一个都画不出来」时，把原因说清楚，并给一键放行。
   真实场景：某条地址只挂着两个旧规则入库的脏值（8 位日期当电话、14 位数字当身份证），
   形态规则把它们全挡掉，画布上就只剩一个孤点——不说清楚就等于"查到了但显示不出来"。 */
function explainLonely(seed){
  const hs = hiddenNbrs(seed.id);
  if (!hs.length) return;
  const shownNbr = [...neighborsOf(seed.id)].filter(oid => {
    if (oid === seed.id) return false;
    const n = state.nodes.get(oid);
    return n && visible(n);
  }).length;
  if (shownNbr > 0) return;          // 还有画得出来的邻居，不必打扰
  const h = document.getElementById('hint');
  h.classList.add('low');
  const cls = hs.slice(0, 4).map(n => `${kindLabel(n.kind)||n.kind} ${esc(n.label)}（${shapeReason(n.kind, n.label)}）`).join(' · ');
  h.style.display = 'block';
  h.innerHTML = `<b>${t('d.lonelyTitle', {label: esc(seed.label), n: hs.length})}</b>
    <div style="margin-top:6px;color:#9fb3c8">${cls}${hs.length > 4 ? ' …' : ''}</div>
    <div style="margin-top:6px;color:#9fb3c8">${t('d.lonelyCause')}</div>
    <button id="revealBtn" style="margin-top:8px">${t('d.lonelyReveal', {n: hs.length})}</button>`;
  const btn = document.getElementById('revealBtn');
  if (btn) btn.onclick = () => { revealNbrs(seed.id); h.style.display = 'none'; };
}

/* 这个节点实有的邻居里，被形态规则挡掉的那些（按 id 放行过的不算） */
function hiddenNbrs(id){
  const out = [];
  for (const oid of neighborsOf(id)){
    if (oid === id) continue;
    const n = state.nodes.get(oid);
    if (!n || state.reveal.has(oid)) continue;
    if (!shapeOK(n.kind, n.label, n.level)) out.push(n);
  }
  return out;
}

/* 按人头放行：把这些邻居画出来（虚线描边标记"形态外的"），只影响当前视图 */
function revealNbrs(id){
  const hs = hiddenNbrs(id);
  if (!hs.length) return;
  for (const n of hs) state.reveal.add(n.id);
  state.gen++;                    // 邻接/筛选缓存全部失效
  // 那条「有关联节点但画不出来」的提示已经过时了，收掉它，别和刚画出来的邻居互相打脸
  const h = document.getElementById('hint');
  if (h && h.classList.contains('low')) h.style.display = 'none';
  flash(t('f.revealed', {n: hs.length}));
  draw();
  if (state.selected) loadDetail(state.selected);
}

function toastEmpty(kw, why){
  const h = document.getElementById('hint');
  h.style.display = 'block';
  h.innerHTML = why
    ? `<b>${t('toast.undrawable', {kw})}</b>${why}`
    : `<b>${t('toast.empty', {kw})}</b>`;
}

/* 手动展开一个节点：拉它的一层邻居并入图，然后重排一次。
   请求期间同一个节点只发一次；用户又发起了新查询时，这包结果直接丢弃，别混进新图。 */
async function expand(id){
  const n = state.nodes.get(id);
  if (!n) return;
  if (state.inflight.has(id)) return;                 // 同一个节点正在请求中，不再重复发
  if (n.expanded && !n.hasMore) { flash(t('f.expanded')); return; }
  n.expanded = true;
  state.inflight.add(id);
  const seq = state.qseq;
  let g;
  try {
    const kp = kindParam();
    const fp = filterQueryParams();
    g = await api(`/api/graph?seed=${id}&depth=1&fanout=40${kp?`&kinds=${kp}`:''}${fp}`);
  } finally {
    state.inflight.delete(id);
  }
  if (seq !== state.qseq) return;
  // mergeGraph 本身是幂等的：节点按 id 覆盖、边按「小|大」去重，
  // 所以即使两轮展开交错返回，也不会出现重复节点或重复连线。
  mergeGraph(g, id);
  const self = state.nodes.get(id);
  if (self) { self.hasMore = false; }
  layout();
}

/* 已经拉过数据的节点：再点一次把"只连着它"的子节点收起来（别的邻居还连着别人，不动） */
function leafChildren(id){
  const deg = new Map();
  for (const e of state.edges){
    deg.set(e.source, (deg.get(e.source)||0)+1);
    deg.set(e.target, (deg.get(e.target)||0)+1);
  }
  return [...neighborsOf(id)]
    .filter(x => x !== id)
    .map(x => state.nodes.get(x))
    .filter(m => m && (deg.get(m.id)||0) <= 1);
}

function collapseLeaves(id){
  const kids = leafChildren(id);
  if (!kids.length) return 0;
  const drop = new Set(kids.map(k => k.id));
  for (const kid of drop){
    state.nodes.delete(kid);
    if (state.selected === kid) state.selected = id;
  }
  state.edges = state.edges.filter(e => !drop.has(e.source) && !drop.has(e.target));
  state.edgeSet = new Set(state.edges.map(e => e.source < e.target ? e.source+'|'+e.target : e.target+'|'+e.source));
  const n = state.nodes.get(id);
  if (n){
    n.expanded = false;
    n.hasMore = true;        // 收起后重新出现 +N 角标，提示"还能再展开"
    n.childrenShown = 0;
  }
  state.gen++;               // 邻居缓存（hover 高亮）跟着失效
  return drop.size;
}

/* Alt + 单击：把这个节点从当前视图里摘掉（连同它的边）。
   只是视图操作，不动库里的数据，刷新或重新查询就会回来。 */
function deleteNode(id){
  const n = state.nodes.get(id);
  if (!n) return;
  state.nodes.delete(id);
  state.edges = state.edges.filter(e => e.source !== id && e.target !== id);
  state.edgeSet = new Set(state.edges.map(e => e.source < e.target ? e.source+'|'+e.target : e.target+'|'+e.source));
  if (state.selected === id){
    state.selected = null;
    document.getElementById('detail').innerHTML =
      '<div style="color:var(--dim)">节点已从视图中移除（刷新或重新查询会回来）</div>';
  }
  if (state.hover === id) state.hover = null;
  state.gen++;
  document.getElementById('hint').style.display = state.nodes.size ? 'none' : 'block';
  draw();
  flash('已移除该节点：Alt+点击 只影响当前视图，库里的数据不动');
}

/* 复制节点文本：Ctrl / ⌘ + 单击 */
async function copyText(txt){
  const t = String(txt ?? '');
  if (!t) return false;
  try{
    if (navigator.clipboard && window.isSecureContext !== false){
      await navigator.clipboard.writeText(t);
      return true;
    }
  }catch(e){}
  // 回退：http://127.0.0.1 之外的老浏览器 / 无权限时用隐藏 textarea
  try{
    const ta = document.createElement('textarea');
    ta.value = t;
    ta.setAttribute('readonly','');
    ta.style.cssText = 'position:fixed;left:-9999px;top:0;opacity:0';
    document.body.appendChild(ta);
    ta.select();
    const ok = document.execCommand('copy');
    document.body.removeChild(ta);
    return ok;
  }catch(e){ return false; }
}

async function copyNode(n){
  if (!n) return;
  const ok = await copyText(n.label);
  const kl = kindLabel(n.kind);
  flash(ok ? (t('f.copied') + ' ' + kl + ': ' + n.label) : (t('f.copyFail') + n.label));
}

/* 右键导出的 PNG/SVG 保存时间：服务端写文件后会把创建/修改时间都设为这个值。
   浏览器原生下载无法设置创建时间，所以优先由本机 pii-graph serve 的
   /api/save-file 直接写文件（默认落到服务端 ~/Downloads，可用 PII_GRAPH_SAVE_DIR 覆盖）；
   旧版服务没有该接口时再退回浏览器下载。 */
const SAVE_FILE_DATE = '1970-01-10 00:13:33';

async function saveGeneratedFile(blob, name, type){
  const mime = type || blob.type || 'application/octet-stream';
  let needRestart = false;
  try{
    const r = await fetch('/api/save-file?name=' + encodeURIComponent(name)
      + '&date=' + encodeURIComponent(SAVE_FILE_DATE), {
      method: 'POST',
      headers: {'content-type': mime},
      body: blob,
    });
    if (r.status === 401){
      showLogin();
    } else if (r.status === 404 || r.status === 405){
      needRestart = true;
    } else if (r.ok){
      const d = await r.json();
      if (d && d.ok) return { mode: 'server', path: d.path || '', birth_ok: d.birth_ok !== false };
    }
  }catch(e){ /* 网络失败或旧版服务：走浏览器下载兜底 */ }
  const ts = new Date(1970, 0, 10, 0, 13, 33).getTime();
  const file = new File([blob], name, { type: mime, lastModified: ts });
  const url = URL.createObjectURL(file);
  const a = document.createElement('a');
  a.href = url; a.download = name;
  document.body.appendChild(a); a.click(); a.remove();
  setTimeout(()=> URL.revokeObjectURL(url), 4000);
  return { mode: 'browser', path: '', needRestart };
}

/* 把当前关系图导出为 PNG：先下载到本地，再尝试写入剪贴板。
   画布本身是全透明的，直接导出会"漏底"，所以先铺一层页面底色（--bg）再合成。
   导出前按"有内容的像素包围盒"自动裁掉四周空白，图再满屏也不会带一大圈空边。
   与三维/二维无关——两种模式都画在同一张 <canvas id="cv"> 上，取当前帧即可。 */
async function saveGraphImage(){
  const src = cv;
  if (!src || !src.width || !src.height){ flash(t('f.noPic')); return; }

  // 先扫出画布上真正有内容的像素包围盒（空白处是全透明的），据此裁掉四周大片空白。
  // 扫描失败（如画布被跨域污染）就退回整张画布。
  let sx = 0, sy = 0, sw = src.width, sh = src.height;
  try{
    const w = src.width, h = src.height;
    const data = src.getContext('2d').getImageData(0, 0, w, h).data;
    let minX = w, minY = h, maxX = -1, maxY = -1;
    for (let y = 0; y < h; y++){
      const row = y * w * 4;
      for (let x = 0; x < w; x++){
        if (data[row + x*4 + 3] > 8){          // alpha>8 才算画了东西，忽略抗锯齿/极淡残留
          if (x < minX) minX = x;
          if (x > maxX) maxX = x;
          if (y < minY) minY = y;
          if (y > maxY) maxY = y;
        }
      }
    }
    if (maxX >= 0){
      const pad = Math.round(16 * DPR);        // 四周留一点呼吸位，别让边界贴死在节点/文字上
      sx = Math.max(0, minX - pad);
      sy = Math.max(0, minY - pad);
      sw = Math.min(w, maxX + 1 + pad) - sx;
      sh = Math.min(h, maxY + 1 + pad) - sy;
    }
  }catch(e){ /* getImageData 失败：保持整张画布 */ }

  const out = document.createElement('canvas');
  out.width = Math.max(1, sw); out.height = Math.max(1, sh);
  const octx = out.getContext('2d');
  const bg = getComputedStyle(document.documentElement).getPropertyValue('--bg').trim()
          || getComputedStyle(document.body).backgroundColor || '#0b0f14';
  octx.fillStyle = bg;
  octx.fillRect(0, 0, out.width, out.height);
  octx.drawImage(src, sx, sy, sw, sh, 0, 0, sw, sh);

  const blob = await new Promise(res => out.toBlob(res, 'image/png'));
  if (!blob){ flash(t('f.exportFail')); return; }

  // 文件名：pii-graph-YYYYMMDD-HHMMSS.png
  const d = new Date(), p = x => String(x).padStart(2, '0');
  const name = `pii-graph-${d.getFullYear()}${p(d.getMonth()+1)}${p(d.getDate())}`
             + `-${p(d.getHours())}${p(d.getMinutes())}${p(d.getSeconds())}.png`;

  // 1) 保存到本地（由服务端写入固定创建/修改时间 1970-01-10 00:13:33）
  const savedP = saveGeneratedFile(blob, name, 'image/png');

  // 2) 复制到剪贴板（需要安全上下文与浏览器支持；失败不影响已保存的图片）
  let copied = false;
  try{
    if (navigator.clipboard && navigator.clipboard.write && window.ClipboardItem){
      await navigator.clipboard.write([new ClipboardItem({ 'image/png': blob })]);
      copied = true;
    }
  }catch(e){ copied = false; }
  const saved = await savedP;

  const where = saved && saved.mode === 'server' && saved.path
    ? ' → ' + saved.path
    : (saved && saved.needRestart ? t('f.needRestart') : '');
  flash((copied ? t('f.savedImg') : t('f.savedImgNoClip')) + esc(where));
}

/* 把当前二维关系图导出为 SVG。节点包在 <g> 里，内嵌一小段脚本让用户在浏览器里直接拖动节点
   （拖节点时连着它的连线跟着走）。坐标按当前视图裁到内容包围盒，打开即是一张完整的图。
   三维视图用的是球面投影坐标，暂不导出。 */
async function saveGraphSVG(){
  if (state.mode === '3d'){ flash(t('f.svg3d')); return; }
  const ns = [...state.nodes.values()].filter(shown);
  if (!ns.length){ flash(t('f.noSvg')); return; }
  const k = state.view.k || 1, vx = state.view.x, vy = state.view.y;

  // 画布上节点/文字的屏幕坐标；标签宽度用主画布上下文量一下，用来把文字也框进包围盒
  ctx.save();
  ctx.font = '12px -apple-system,PingFang SC,sans-serif';
  const items = ns.map(n => {
    const x = n.x * k + vx, y = n.y * k + vy, r = Math.max(3, radius(n) * k);
    const tw = ctx.measureText(n.label || '').width;
    return { n, x, y, r, tw };
  });
  ctx.restore();

  let left = Infinity, top = Infinity, right = -Infinity, bottom = -Infinity;
  for (const it of items){
    left = Math.min(left, it.x - it.r, it.x - it.tw / 2);
    right = Math.max(right, it.x + it.r, it.x + it.tw / 2);
    top = Math.min(top, it.y - it.r);
    bottom = Math.max(bottom, it.y + it.r + 16);
  }
  const pad = 20;
  left -= pad; top -= pad; right += pad; bottom += pad;
  const W = Math.max(1, Math.round(right - left));
  const H = Math.max(1, Math.round(bottom - top));
  // 把坐标平移到以 (0,0) 为左上，之后就不需要外层 translate，拖拽换算也简单
  for (const it of items){ it.x -= left; it.y -= top; }

  const bg = getComputedStyle(document.documentElement).getPropertyValue('--bg').trim()
          || getComputedStyle(document.body).backgroundColor || '#0b0f14';

  const pos = new Map(items.map(it => [it.n.id, it]));
  const seen = new Set();
  const edgeEls = [];
  for (const e of state.edges){
    const A = pos.get(e.source), B = pos.get(e.target);
    if (!A || !B) continue;
    const key = e.source < e.target ? e.source + '|' + e.target : e.target + '|' + e.source;
    if (seen.has(key)) continue;
    seen.add(key);
    const stroke = e.family ? '#b98a2e' : '#5a6b80';
    const w = Math.min(2.5, 0.6 + Math.log2(1 + (e.weight || 1)) * 0.5);
    edgeEls.push('<line class="e" data-a="' + esc(e.source) + '" data-b="' + esc(e.target) + '"'
      + ' x1="' + A.x.toFixed(1) + '" y1="' + A.y.toFixed(1) + '"'
      + ' x2="' + B.x.toFixed(1) + '" y2="' + B.y.toFixed(1) + '"'
      + ' stroke="' + stroke + '" stroke-width="' + w.toFixed(2) + '" stroke-opacity="0.55"/>');
  }

  const nodeEls = items.map(it => {
    const c = (KIND[it.n.kind] || {}).color || '#888';
    const sx = it.n.kind === 'idcard' ? idSex(it.n.label) : null;
    const sex = sx === 'male' ? '♂' : (sx === 'female' ? '♀' : '');
    const sexFill = sx === 'male' ? '#5aa9ff' : '#ff8fc7';
    const x = it.x.toFixed(1), y = it.y.toFixed(1), r = it.r.toFixed(1);
    let g = '<g class="n" data-id="' + esc(it.n.id) + '" data-cx="' + x + '" data-cy="' + y + '" style="cursor:grab">'
      + '<circle cx="' + x + '" cy="' + y + '" r="' + r + '" fill="' + c + '" fill-opacity="0.85" stroke="#0b0f14" stroke-width="0.6"/>'
      + '<text x="' + x + '" y="' + (it.y + it.r + 13).toFixed(1) + '" font-size="12" fill="#dbe7f3" text-anchor="middle"'
      + ' style="paint-order:stroke;stroke:#0b0f14;stroke-width:2.5px;stroke-linejoin:round">' + esc(it.n.label) + '</text>';
    if (sex) g += '<text x="' + (it.x + it.r * 0.72).toFixed(1) + '" y="' + (it.y - it.r * 0.72).toFixed(1)
      + '" font-size="11" fill="' + sexFill + '" text-anchor="middle">' + sex + '</text>';
    return g + '</g>';
  }).join('');

  // 内嵌拖拽脚本（不含反引号/模板占位，避免和外层脚本冲突）：按下节点 → 移动分组 → 同步连线端点
  const dragScript =
`(function(){
  var svg=document.documentElement, centers={};
  var groups=svg.querySelectorAll('g.n');
  for(var i=0;i<groups.length;i++){var g=groups[i];centers[g.getAttribute('data-id')]={x:parseFloat(g.getAttribute('data-cx')),y:parseFloat(g.getAttribute('data-cy'))};}
  var lines=svg.querySelectorAll('line.e'), drag=null;
  function toUser(ev){var p=svg.createSVGPoint();p.x=ev.clientX;p.y=ev.clientY;var m=svg.getScreenCTM();return m?p.matrixTransform(m.inverse()):p;}
  svg.addEventListener('pointerdown',function(ev){
    var t=ev.target;
    while(t&&t!==svg){if(t.tagName&&t.tagName.toLowerCase()==='g'&&t.getAttribute('data-id'))break;t=t.parentNode;}
    if(!t||t===svg)return;
    var id=t.getAttribute('data-id'),c=centers[id];if(!c)return;
    ev.preventDefault();
    var p=toUser(ev);
    drag={g:t,id:id,dx:c.x-p.x,dy:c.y-p.y,ox:parseFloat(t.getAttribute('data-cx')),oy:parseFloat(t.getAttribute('data-cy'))};
    if(t.setPointerCapture){try{t.setPointerCapture(ev.pointerId);}catch(e){}}
    t.style.cursor='grabbing';
  });
  svg.addEventListener('pointermove',function(ev){
    if(!drag)return;
    var p=toUser(ev),nx=p.x+drag.dx,ny=p.y+drag.dy;
    centers[drag.id]={x:nx,y:ny};
    drag.g.setAttribute('transform','translate('+(nx-drag.ox)+' '+(ny-drag.oy)+')');
    for(var i=0;i<lines.length;i++){var L=lines[i];if(L.getAttribute('data-a')===drag.id){L.setAttribute('x1',nx);L.setAttribute('y1',ny);}if(L.getAttribute('data-b')===drag.id){L.setAttribute('x2',nx);L.setAttribute('y2',ny);}}
  });
  function stop(){if(drag){drag.g.style.cursor='grab';drag=null;}}
  svg.addEventListener('pointerup',stop);
  svg.addEventListener('pointercancel',stop);
})();`;
  const OPEN = '<scr' + 'ipt type="application/ecmascript"><![CDATA[';
  const CLOSE = ']]><\/scr' + 'ipt>';

  const svg = '<?xml version="1.0" encoding="UTF-8"?>\n'
    + '<svg xmlns="http://www.w3.org/2000/svg" width="' + W + '" height="' + H + '" viewBox="0 0 ' + W + ' ' + H + '" style="touch-action:none">'
    + '<rect x="0" y="0" width="' + W + '" height="' + H + '" fill="' + bg + '"/>'
    + edgeEls.join('') + nodeEls
    + OPEN + dragScript + CLOSE
    + '</svg>';

  const blob = new Blob([svg], { type: 'image/svg+xml;charset=utf-8' });
  const d = new Date(), p = x => String(x).padStart(2, '0');
  const name = 'pii-graph-' + d.getFullYear() + p(d.getMonth()+1) + p(d.getDate())
             + '-' + p(d.getHours()) + p(d.getMinutes()) + p(d.getSeconds()) + '.svg';
  const saved = await saveGeneratedFile(blob, name, 'image/svg+xml');
  const where = saved && saved.mode === 'server' && saved.path
    ? ' → ' + saved.path
    : (saved && saved.needRestart ? t('f.needRestart') : '');
  flash(t('f.savedSvg') + esc(where));
}

let flashT = 0;
function flash(msg){
  const t = document.getElementById('tip');
  clearTimeout(flashT);
  t.style.display='block'; t.style.left='50%'; t.style.top='16px'; t.style.transform='translateX(-50%)';
  t.innerHTML = `<b>${msg}</b>`;
  flashT = setTimeout(()=>{ t.style.display='none'; t.style.transform=''; }, 1400);
}

/* ---------- 右侧详情 ---------- */
async function loadDetail(id){
  const d = await api(`/api/node/${id}?${filterQueryParams().replace(/^&/, '')}`);
  if (d.error) return;
  const c = (KIND[d.kind]||{}).color || '#888';
  const order = ['name','phone','idcard','address','postal','agent'];
  let html = `<div class="chip" style="background:${c}22;color:${c}">${kindLabel(d.kind) || d.kind}</div>
    <div style="font-size:16px;font-weight:700;word-break:break-all">${esc(d.label)}</div>
    <div class="kv"><span>${t('d.records')}</span><b>${fmt(d.hits)}${t('d.unitItems')}</b></div>
    <div class="kv"><span>${t('d.linked')}</span><b>${fmt(d.deg)}${t('d.unitNodes')}</b></div>`;

  // 身份证：前 6 位是地区码，7~14 位是生日——这两条能直接判断"这号是不是真的"
  if (d.kind === 'idcard'){
    const i = idInfo(d.label);
    if (i){
      const sx = idSex(d.label);
      if (sx) html += `<div class="kv"><span>${t('d.sex')}</span><b style="color:${SEX_COLOR[sx]}">${SEX_ICON[sx]} ${t(sx==='male'?'d.sexMale':'d.sexFemale')}</b></div>`;
      html += `<div class="kv"><span>${t('d.region')}</span><b>${esc(i.region || t('d.unknownRegion'))}</b></div>
        <div class="kv"><span>${t('d.birth')}</span><b>${t('d.birthVal', {date: `${i.y}-${pad2(i.m)}-${pad2(i.d)}`, age: i.age})}</b></div>
        <div class="kv"><span>${t('d.checksum')}</span><b style="color:${i.ok?'#33c48d':'#ffd166'}">${i.ok?t('d.ok'):t('d.mismatch')}</b></div>`;
    } else {
      html += `<div class="kv"><span>${t('d.form')}</span><b style="color:#ff8b8b">${t('d.invalidId')}</b></div>`;
    }
  }

  // 电话：给一个能直接点的拨号链接（手机上是 tel:，桌面会交给 FaceTime/Phone 之类）
  if (d.kind === 'phone'){
    const tel = telOf(d.label);
    html += tel
      ? `<div class="kv"><span>${t('d.call')}</span><b><a href="tel:${tel}" style="color:#7fd4ff;text-decoration:none">📞 ${esc(tel)}</a>${COARSE ? `<span style="color:var(--dim);font-weight:400"> · ${t('d.orLongPress')}</span>` : ''}</b></div>`
      : `<div class="kv"><span>${t('d.call')}</span><b style="color:#ff8b8b">${t('d.noDial')}</b></div>`;
  }

  for (const k of order){
    const cnt = d.counts[k] || 0;
    if (!cnt) continue;
    let arr = (d.neighbors[k] || []).slice(0, 12);
    // 和画布用同一条形态规则：这一栏只列「画得出来」的邻居，
    // 被挡掉的统一落到下面「图上未显示」那段（带原因），不会两头都出现
    arr = arr.filter(it => {
      const n = state.nodes.get(it.id);
      return shapeOK(k, it.label, n ? n.level : 1);
    });
    if (!arr.length) continue;
    // 身份证邻居已由后台按筛选条件过滤（/api/node 带筛选参数），前端不再判断性别/年龄
    const kl = kindLabel(k);
    const head = k === 'phone'
      ? `${kl} · ${fmt(arr.length)}<span style="color:var(--dim);font-weight:400"> · ${t('d.mobileOnly')}</span>`
      : `${kl} · ${cnt}`;
    html += `<div class="grp" style="color:${(KIND[k]||{}).color}">${head}</div>`;
    for (const it of arr){
      const cid = canonicalIdFor(k, it.label, it.id);   // 图上已有同身份节点时点过去用同一个 ID
      html += `<div class="nbr" data-id="${cid}">
        <span class="l">${esc(it.label)}${it.family?' <span style="color:#ffd166">'+t('d.family')+'</span>':''}</span>
        <span class="c">${fmt(it.hits)}</span></div>`;
    }
    if (k !== 'phone' && cnt > arr.length) html += `<div class="grp">… ${t('d.moreNotShown', {n: fmt(cnt-arr.length)})}</div>`;
  }
  // 「关联 2 个」但画布上空的：把被形态规则挡掉的邻居点名，并给一键放行。
  // 以前这类邻居在电话一栏是直接 continue 掉的，人只能看到"关联 2 个"却说不出为什么没有图。
  const hs = hiddenNbrs(d.id);
  if (hs.length){
    html += `<div class="grp" style="color:#ffd166">${t('d.hiddenOnCanvas', {n: fmt(hs.length)})}</div>`;
    for (const n of hs.slice(0, 8)){
      html += `<div class="nbr offshape" data-nid="${n.id}">
        <span class="l">${esc(n.label)} <span style="color:#ffd166">${shapeReason(n.kind, n.label)}</span></span>
        <span class="c">${kindLabel(n.kind) || n.kind}</span></div>`;
    }
    if (hs.length > 8) html += `<div class="grp">… ${t('d.more', {n: fmt(hs.length - 8)})}</div>`;
    html += `<div style="margin-top:8px"><button id="revealBtn2">${t('d.showOnCanvas', {n: hs.length})}</button></div>`;
  }

  document.getElementById('detail').innerHTML = html;
  document.querySelectorAll('.nbr').forEach(el=>{
    el.onclick = (ev) => {
      const id = el.dataset.id;
      if (!id) return;                        // 「图上未显示」那一栏不是可钻探节点
      if (ev.ctrlKey || ev.metaKey){ copyNode(state.nodes.get(id) || {label: el.querySelector('.l')?.textContent?.trim(), kind: d.kind}); return; }
      state.selected = id; loadDetail(id); expand(id); draw();
    };
  });
  const rb = document.getElementById('revealBtn2');
  if (rb) rb.onclick = () => revealNbrs(d.id);
}

function renderHits(n){
  const c = (KIND[n.kind]||{}).color || '#888';
  const apx = n.match && n.match !== 'exact'
    ? `<div class="m" style="color:#ffd166">${t(n.match === 'regex' ? 'hits.matchRegex' : n.match === 'prefix' ? 'hits.matchPrefix' : 'hits.matchSub')}</div>` : '';
  document.getElementById('hits').innerHTML =
    `<div class="hit" title="${t('d.copyTitle')}"><div class="t" style="color:${c}">${shapeSVG(n.kind, c, 12)} ${esc(n.label)}</div>
      <div class="m">${kindLabel(n.kind) || n.kind} · ${t('d.hits')} ${fmt(n.hits)} · ${t('d.links')} ${fmt(n.deg)}</div>${apx}</div>`;
}

function esc(s){ return String(s).replace(/[&<>"]/g, c=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;'}[c])); }

/* ---------- 交互 ---------- */
function toWorld(px, py){
  return {x:(px - state.view.x)/state.view.k, y:(py - state.view.y)/state.view.k};
}
function pick(px, py){
  if (state.mode === '3d') return pick3(px, py);
  const p = toWorld(px, py);
  let best = null, bd = 1e9;
  // 触屏手指比鼠标指针粗：给节点多留一点点击容差
  const slop = 8 + (COARSE ? 12 : 0);
  for (const n of state.nodes.values()){
    if (!shown(n)) continue;
    const d = Math.hypot(n.x-p.x, n.y-p.y);
    const tol = Math.max(radius(n), extentOf(n.kind, radius(n))) + slop/Math.max(state.view.k, 0.2);
    if (d < tol && d < bd){ bd = d; best = n; }
  }
  return best;
}

cv.addEventListener('mousedown', ev=>{
  if (state.pinch || Date.now() - (state.pinchAt || 0) < 600 || Date.now() - (state.touchAt || 0) < 700) return;   // 触摸/双指手势后吞掉合成鼠标事件
  const r = cv.getBoundingClientRect();
  const mx = ev.clientX-r.left, my = ev.clientY-r.top;
  if (state.mode === '3d'){
    // 三维里拖的是球本身：按下的位置是不是节点，决定松手后是"选中"还是"只转了一下"
    const n = pick3(mx, my);
    state.rot = {x: mx, y: my, yaw: state.r3.yaw, pitch: state.r3.pitch, moved: false, id: n ? n.id : null};
    state.hover = n ? n.id : null;
    cv.style.cursor = n ? 'pointer' : 'grabbing';
    draw();
    return;
  }
  const n = pick(mx,my);
  if (n){
    // 拖动：只把被拖的节点钉在光标上，邻居交给弹簧去"拽"——
    // 以前是把 1 层邻居整体平移（刚性），看着像拖一张纸；现在是力导向跟着走
    const w = toWorld(mx, my);
    state.hover = n.id;
    cv.style.cursor = 'grabbing';
    n.vx = n.vy = 0;
    state.drag = {
      id: n.id, moved: false,
      offX: n.x - w.x, offY: n.y - w.y,
      tx: n.x, ty: n.y, sx: mx, sy: my,
    };
    if (!animating) loop();        // 拖动期间力导向要一直在跑
  }
  else { state.panning = {x:mx, y:my, ox:state.view.x, oy:state.view.y}; state.fitted = false; }
});

cv.addEventListener('mousemove', ev=>{
  if (state.pinch || Date.now() - (state.touchAt || 0) < 700) return;
  const r = cv.getBoundingClientRect();
  const mx = ev.clientX-r.left, my = ev.clientY-r.top;
  const tip = document.getElementById('tip');
  if (state.mode === '3d'){
    if (state.rot){
      const dx = mx - state.rot.x, dy = my - state.rot.y;
      if (!state.rot.moved && Math.hypot(dx, dy) > 3){ state.rot.moved = true; tip.style.display = 'none'; }
      if (state.rot.moved){
        state.r3.yaw = state.rot.yaw + dx * 0.008;
        state.r3.pitch = Math.max(-1.35, Math.min(1.35, state.rot.pitch - dy * 0.008));
        draw();
      }
      return;
    }
    const nb = pick3(mx, my);
    const nextHover = nb ? nb.id : null;
    if (state.hover !== nextHover){ state.hover = nextHover; draw(); }
    cv.style.cursor = nb ? 'pointer' : 'grab';
    if (nb && Date.now() - lastClickAt > 600){
      clearTimeout(flashT);
      tip.style.transform = '';
      tip.style.display = 'block';
      tip.style.left = Math.min(mx+14, W-300)+'px';
      tip.style.top = (my+14)+'px';
      const dk = Object.entries(KIND).find(([k]) => k === nb.kind);
      tip.innerHTML = `<b style="color:${dk?dk[1].color:'#fff'}">${esc(nb.label)}</b><br>
        ${t('d.hits')} ${fmt(nb.hits)} · ${t('d.links')} ${fmt(nb.deg)}${nb.hasMore?' · <span style="color:#ffd166">'+t('f.expandable')+'</span>':''}${shapeNote(nb)}`;
    } else tip.style.display = 'none';
    return;
  }
  if (state.drag){
    const n = state.nodes.get(state.drag.id);
    if (n){
      const w = toWorld(mx, my);
      state.drag.tx = w.x + state.drag.offX;
      state.drag.ty = w.y + state.drag.offY;
      n.vx = n.vy = 0;
      if (!state.drag.moved && Math.hypot(mx-state.drag.sx, my-state.drag.sy) > 3){
        state.drag.moved = true;
        tip.style.display = 'none';   // 一开始拖就别再显示悬停框
      }
      if (!animating) loop();
    }
    return;
  }
  if (state.panning){
    state.view.x = state.panning.ox + (mx-state.panning.x);
    state.view.y = state.panning.oy + (my-state.panning.y);
    draw(); return;
  }
  const n = pick(mx,my);
  const nextHover = n ? n.id : null;
  if (state.hover !== nextHover){ state.hover = nextHover; draw(); }
  cv.style.cursor = n ? 'pointer' : 'grab';
  if (n && Date.now() - lastClickAt > 600){
    clearTimeout(flashT);
    tip.style.transform = '';
    tip.style.display='block';
    tip.style.left = Math.min(mx+14, W-300)+'px';
    tip.style.top = (my+14)+'px';
    const dk = Object.entries(KIND).find(([k])=>k===n.kind);
    tip.innerHTML = `<b style="color:${dk?dk[1].color:'#fff'}">${esc(n.label)}</b><br>
      ${t('d.hits')} ${fmt(n.hits)} · ${t('d.links')} ${fmt(n.deg)}${n.hasMore?' · <span style="color:#ffd166">'+t('f.expandable')+'</span>':''}${shapeNote(n)}${COARSE ? '<br><span style="color:#7fd4ff">'+t('f.longPressMenu')+'</span>' : ''}`;
  } else tip.style.display='none';
});

cv.addEventListener('mouseleave', ()=>{
  if (state.hover){ state.hover = null; draw(); }
  document.getElementById('tip').style.display = 'none';
});

/* ---------- 移动端：长按节点弹出操作菜单（电话节点可拨打/删除） ----------
   只绑 touch* 事件，桌面的鼠标完全不受影响；长按成功后浏览器会补发一次合成
   mouseup，这里用 state.lpAt 把它拦掉，免得"拨号"顺带把节点选中/展开。 */
const LP_SLOP = 12;
const COARSE = (() => { try { return matchMedia('(pointer: coarse)').matches; } catch(e){ return false; } })();
let lp = null;

/* 能拨的号码：手机 / 座机都要；400、800 是服务号，不拨 */
function telOf(label){
  const s = String(label || '').trim();
  const k = phoneKind(s);
  if (k === 'mobile' || k === 'landline') return s.replace(/[^0-9+]/g, '');
  return null;
}

let lastDial = { id: null, at: 0 };
function dialNode(id){
  const n = state.nodes.get(id);
  const tel = n && n.kind === 'phone' ? telOf(n.label) : null;
  if (!tel) return false;
  // 安卓长按会先甩一个 contextmenu（下面接住了）、iOS 走 550ms 计时器：
  // 两条路可能先后触发，1.2s 内同一个节点只拨一次
  if (lastDial.id === id && Date.now() - lastDial.at < 1200) return false;
  lastDial = { id, at: Date.now() };
  try { if (navigator.vibrate) navigator.vibrate(18); } catch(e){}
  flash(t('f.dialing', {tel}));
  try { location.href = 'tel:' + tel; } catch(e){}
  return true;
}

function lpCancel(){
  if (lp && lp.timer) clearTimeout(lp.timer);
  lp = null;
}

/* 触屏上没有鼠标悬停：手指按住/滑过节点时显示同样的邻居高亮与提示框 */
function showNodeTip(n, mx, my){
  if (!n) return;
  const tip = document.getElementById('tip');
  clearTimeout(flashT);
  tip.style.transform = '';
  const dk = KIND[n.kind] || {};
  tip.innerHTML = `<b style="color:${dk.color||'#fff'}">${esc(n.label)}</b><br>`
    + `${t('d.hits')} ${fmt(n.hits)} · ${t('d.links')} ${fmt(n.deg)}`
    + `${n.hasMore ? ' · <span style="color:#ffd166">'+t('f.expandable')+'</span>' : ''}${shapeNote(n)}`
    + `${COARSE ? '<br><span style="color:#7fd4ff">' + t('f.longPressMenu') + (n.kind === 'phone' && telOf(n.label) ? t('f.dialDelete') : '') + '</span>' : ''}`;
  tip.style.display = 'block';
  const tw = tip.offsetWidth || 220, th = tip.offsetHeight || 60;
  tip.style.left = Math.max(6, Math.min(mx + 14, Math.max(6, W - tw - 6))) + 'px';
  tip.style.top = Math.max(6, Math.min(my + 14, Math.max(6, H - th - 6))) + 'px';
}

let touchG = null;
function touchCancelG(){
  if (touchG){
    if (touchG.holdTimer) clearTimeout(touchG.holdTimer);
    touchG = null;
  }
}

/* ---------- 触屏双指缩放：以两指中点为锚放大/缩小，同时跟随中点平移 ---------- */
function pinchInit(ev){
  const r = cv.getBoundingClientRect();
  const a = ev.touches[0], b = ev.touches[1];
  const mx = (a.clientX + b.clientX) / 2 - r.left;
  const my = (a.clientY + b.clientY) / 2 - r.top;
  const d = Math.hypot(a.clientX - b.clientX, a.clientY - b.clientY) || 1;
  lpCancel();
  touchCancelG();
  state.drag = null;
  state.panning = null;
  state.rot = null;
  state.hover = null;
  document.getElementById('tip').style.display = 'none';
  const k = state.view.k || 1;
  state.pinch = {
    d, mx, my, k,
    wx: (mx - state.view.x) / k,
    wy: (my - state.view.y) / k,
    zoom: state.r3.zoom,
  };
  state.fitted = false;
}

cv.addEventListener('touchstart', ev=>{
  if (ev.touches.length >= 2){
    // 画布已有 touch-action:none + touchmove 里 preventDefault，这里不再 preventDefault：
    // 某些移动浏览器会因此吞掉后续 touchmove，导致捏合手势失效
    if (!state.pinch) pinchInit(ev);
    return;
  }
  if (state.pinch) return;         // 双指松开一根后，剩下的手指不当作新手势
  lpCancel();
  touchCancelG();
  if (ev.touches.length !== 1) return;
  const t = ev.touches[0];
  const r = cv.getBoundingClientRect();
  const mx = t.clientX - r.left, my = t.clientY - r.top;
  const n = state.mode === '3d' ? pick3(mx, my) : pick(mx, my);
  // 单指：按节点=悬停预览/拖节点，按空白=平移画布（三维里单指旋转）
  touchG = {
    sx: t.clientX, sy: t.clientY, lx: mx, ly: my,
    id: n ? n.id : null, node: n || null,
    moved: false, held: false, holdTimer: 0,
    ox: state.view.x, oy: state.view.y,
    yaw: state.r3.yaw, pitch: state.r3.pitch,
  };
  if (n){
    state.hover = n.id;
    showNodeTip(n, mx, my);
    draw();
    // 长按节点：弹出该节点的操作菜单（删除节点；电话节点可在菜单里直接拨打）
    touchG.holdTimer = setTimeout(()=>{
      if (!touchG || touchG.moved) return;
      if (!ctxEl.hidden) return;
      touchG.held = true;
      touchG.menuOpened = true;
      state.lpCtxAt = Date.now();
      lpCancel();
      try { if (navigator.vibrate) navigator.vibrate(8); } catch(e){}
      document.getElementById('tip').style.display = 'none';
      state.hover = null;
      openCtx(touchG.sx, touchG.sy, state.nodes.get(touchG.id) || touchG.node);
      draw();
    }, 520);
  } else {
    // 长按空白区域：弹出与桌面右键相同的菜单（自动布局 / 适配 / 保存图）
    touchG.holdTimer = setTimeout(()=>{
      if (!touchG || touchG.moved) return;
      if (!ctxEl.hidden) return;
      touchG.held = true;
      touchG.menuOpened = true;
      state.lpCtxAt = Date.now();
      try { if (navigator.vibrate) navigator.vibrate(8); } catch(e){}
      openCtx(touchG.sx, touchG.sy, null);
    }, 520);
  }
}, { passive: false });

cv.addEventListener('touchmove', ev=>{
  if (state.pinch){
    if (ev.touches.length < 2) return;
    if (ev.cancelable) ev.preventDefault();
    const r = cv.getBoundingClientRect();
    const a = ev.touches[0], b = ev.touches[1];
    const mx = (a.clientX + b.clientX) / 2 - r.left;
    const my = (a.clientY + b.clientY) / 2 - r.top;
    const d = Math.hypot(a.clientX - b.clientX, a.clientY - b.clientY) || 1;
    const P = state.pinch;
    if (state.mode === '3d'){
      state.r3.zoom = Math.max(0.35, Math.min(4, P.zoom * d / P.d));
    } else {
      const k = Math.max(0.15, Math.min(3, P.k * d / P.d));
      state.view.k = k;
      state.view.x = mx - P.wx * k;
      state.view.y = my - P.wy * k;
    }
    draw();
    return;
  }
  if (touchG){
    if (touchG.menuOpened){ if (ev.cancelable) ev.preventDefault(); return; }
    const t = ev.touches[0];
    if (!t) return;
    const r = cv.getBoundingClientRect();
    const mx = t.clientX - r.left, my = t.clientY - r.top;
    const dx = t.clientX - touchG.sx, dy = t.clientY - touchG.sy;
    if (!touchG.moved && Math.hypot(dx, dy) > 6){
      touchG.moved = true;
      if (touchG.holdTimer){ clearTimeout(touchG.holdTimer); touchG.holdTimer = 0; }
      lpCancel();
      if (touchG.node && state.mode !== '3d'){
        const w = toWorld(touchG.lx, touchG.ly);
        touchG.node.vx = touchG.node.vy = 0;
        state.drag = {
          id: touchG.id, moved: true,
          offX: touchG.node.x - w.x, offY: touchG.node.y - w.y,
          tx: touchG.node.x, ty: touchG.node.y, sx: touchG.lx, sy: touchG.ly,
        };
      } else if (state.mode !== '3d'){
        state.panning = { x: touchG.lx, y: touchG.ly, ox: touchG.ox, oy: touchG.oy };
        state.fitted = false;
        state.hover = null;
      }
      document.getElementById('tip').style.display = 'none';
      draw();
      if (state.drag && !animating) loop();
    }
    if (!touchG.moved) return;
    if (ev.cancelable) ev.preventDefault();
    if (state.mode === '3d'){
      state.r3.yaw = touchG.yaw + dx * 0.008;
      state.r3.pitch = Math.max(-1.35, Math.min(1.35, touchG.pitch - dy * 0.008));
      draw();
    } else if (state.drag){
      const n = state.nodes.get(state.drag.id);
      if (n){
        const w = toWorld(mx, my);
        state.drag.tx = w.x + state.drag.offX;
        state.drag.ty = w.y + state.drag.offY;
        n.vx = n.vy = 0;
        if (!animating) loop();
      }
    } else if (state.panning){
      state.view.x = touchG.ox + dx;
      state.view.y = touchG.oy + dy;
      draw();
    }
    return;
  }
  if (!lp) return;
  const t = ev.touches[0];
  if (!t) { lpCancel(); return; }
  // 手指一动就是拖图/缩放/拖动节点，不能当成"长按"
  if (Math.hypot(t.clientX - lp.x, t.clientY - lp.y) > LP_SLOP) lpCancel();
}, { passive: false });

cv.addEventListener('touchend', ev=>{
  if (lp && lp.fired) state.lpAt = Date.now();
  lpCancel();
  if (state.pinch && ev.touches.length < 2){
    state.pinch = null;
    state.pinchAt = Date.now();
    state.touchAt = Date.now();
    return;
  }
  if (touchG){
    const tg = touchG;
    touchCancelG();
    document.getElementById('tip').style.display = 'none';
    if (state.drag){
      const moved = state.drag.moved;
      const id = state.drag.id;
      const dn = state.nodes.get(id);
      state.drag = null;
      if (moved){
        if (dn){
          dn.fixed = true;
          dn.vx = dn.vy = 0;
        }
        simLeft = Math.max(simLeft, 24);
        if (!animating) loop();
      } else if (!tg.held && id != null){
        selectNode(id);
      }
    } else if (state.panning){
      state.panning = null;
    } else if (!tg.moved && !tg.held && tg.id != null){
      selectNode(tg.id);
    }
    // 触摸结束后清掉悬停高亮与提示（触屏没有 mouseleave，不能让它粘在屏幕上）
    if (state.hover){ state.hover = null; }
    state.touchAt = Date.now();
    draw();
    return;
  }
  state.touchAt = Date.now();
  if (state.pinch){ state.pinch = null; state.pinchAt = Date.now(); }
}, { passive: false });
cv.addEventListener('touchcancel', ev=>{
  lpCancel();
  touchCancelG();
  state.drag = null;
  state.panning = null;
  if (state.pinch){
    state.pinch = null;
    state.pinchAt = Date.now();
  }
  if (state.hover) state.hover = null;
  document.getElementById('tip').style.display = 'none';
  state.touchAt = Date.now();
  draw();
}, { passive: false });
// Safari 的非标准手势事件也拦掉，避免页面整体缩放
cv.addEventListener('gesturestart', ev=>ev.preventDefault(), { passive: false });
cv.addEventListener('gesturechange', ev=>ev.preventDefault(), { passive: false });

addEventListener('mouseup', ev=>{
  // 长按已经拨出去了：拦掉浏览器补发的合成 mouseup，别顺手选中/展开节点
  if (state.lpAt && Date.now() - state.lpAt < 900){
    state.lpAt = 0;
    state.drag = null;
    state.panning = null;
    cv.style.cursor = 'grab';
    return;
  }
  if (state.pinch || Date.now() - (state.pinchAt || 0) < 600 || Date.now() - (state.touchAt || 0) < 700){
    state.drag = null;
    state.panning = null;
    cv.style.cursor = 'grab';
    return;
  }
  if (state.mode === '3d' && state.rot){
    const rt = state.rot;
    state.rot = null;
    cv.style.cursor = 'grab';
    if (!rt.moved && rt.id){
      if (ev.altKey) deleteNode(rt.id);
      else if (ev.ctrlKey || ev.metaKey) copyNode(state.nodes.get(rt.id));
      else selectNode(rt.id);
    }
    return;
  }
  if (state.drag){
    const moved = state.drag.moved;
    const id = state.drag.id;
    const dn = state.nodes.get(id);
    state.drag = null;
    if (moved){
      // 松手后把节点钉在落点：邻居用软弹簧慢慢靠拢，节点本身不再被拉回原位
      if (dn){
        dn.fixed = true;
        dn.vx = dn.vy = 0;
      }
      simLeft = Math.max(simLeft, 24);
      if (!animating) loop();
    } else {
      // Alt+点击 移除节点 / Ctrl ⌘+单击 复制文本 / 单击 展开-收起
      if (ev.altKey){ deleteNode(id); }
      else if (ev.ctrlKey || ev.metaKey){ copyNode(state.nodes.get(id)); }
      else { selectNode(id); }
    }
  }
  state.panning = null;
  cv.style.cursor = 'grab';
});

let lastClickAt = 0;
function selectNode(id){
  lastClickAt = Date.now();
  document.getElementById('tip').style.display = 'none';
  state.selected = id;
  const n = state.nodes.get(id);
  if (!n) return;
  if (n.expanded){
    const k = collapseLeaves(id);
    if (k){
      renderHits(n); loadDetail(id); draw();
      flash(`已收起 ${k} 个只连着它的子节点（再点一次重新展开）`);
      return;
    }
  }
  renderHits(n); loadDetail(id); draw(); expand(id);
}

/* ---------- 右键菜单 ---------- */
const ctxEl = document.getElementById('ctxmenu');
let ctxNode = null;

function closeCtx(){
  ctxEl.hidden = true;
  ctxNode = null;
}

/* 重新算布局：力导向跑热 → 交叉消除 → 按新范围取景 */
/* 把"一个父节点的一圈孩子"当成整组：整体转个角度、或把扇形收窄/张开放，
   一次动一群，比一个点一个点挪有效得多 —— 星形图里绝大多数交叉来自扇形的朝向和宽窄。 */
function optimizeFans(rounds){
  const mov = [...state.nodes.values()].filter(n => shown(n) && (n.level||0) > 0);
  if (mov.length < 3 || state.nodes.size > 400 || state.edges.length > 700) return edgeCrossings();
  let best = edgeCrossings();
  if (!best) return 0;
  const groups = new Map();
  for (const n of mov){
    const p = parentOfNode(n);
    if (!p) continue;
    if (!groups.has(p.id)) groups.set(p.id, {p, kids: []});
    groups.get(p.id).kids.push(n);
  }
  for (let r = 0; r < (rounds || 3) && best > 0; r++){
    for (const g of groups.values()){
      const kids = g.kids;
      if (kids.length < 2) continue;
      const p = g.p;
      const base = kids.map(k => ({k, ang: Math.atan2(k.y-p.y, k.x-p.x), rad: (Math.hypot(k.x-p.x, k.y-p.y) || 70)}));
      const apply = (d, sc) => {
        for (const b of base){
          const a = b.ang + d, rr = b.rad * sc;
          b.k.x = p.x + Math.cos(a)*rr;
          b.k.y = p.y + Math.sin(a)*rr;
          b.k.vx = b.k.vy = 0;
        }
      };
      // 1) 整扇形旋转：默认 24 个候选角，图大就少试几个
      const cand = state.edges.length > 120 ? 8 : 24;
      let bd = 0, bc = best;
      for (let i=1;i<=cand;i++){
        const d = i/cand*Math.PI*2;
        apply(d, 1);
        const c = edgeCrossings();
        if (c < bc){ bc = c; bd = d; }
      }
      // 2) 扇形收放：从最好角度出发再调半径
      let bs = 1;
      apply(bd, 1);
      // 只小幅收放，避免为了消交叉把某些分支的线拉得过长/挤得过密
      for (const sc of [0.9,0.95,1.05,1.1]){
        apply(bd, sc);
        const c = edgeCrossings();
        if (c < bc){ bc = c; bs = sc; }
      }
      apply(bd, bs);
      if (bc < best) best = bc;
    }
  }
  return best;
}

/* 时间盒退火：允许偶尔走更差的解，跳出"绕圈微调"卡住的局部最优。
   代价 = 交叉数；另外硬性禁止把节点叠到一起（否则"零交叉"只是把点堆成一团）。 */
function annealCrossings(budgetMs){
  const ns = [...state.nodes.values()].filter(shown);
  if (ns.length < 4 || state.edges.length > 200) return edgeCrossings();
  // 不允许把节点挪进另一个节点的安全圈（按每个节点自己的半径算，大小节点都照顾到）
  const tooClose = (n) => {
    const need0 = nodeClearance(n);
    for (const m of ns){
      if (m === n) continue;
      if (Math.hypot(m.x-n.x, m.y-n.y) < need0 + nodeClearance(m)) return true;
    }
    return false;
  };
  let cur = edgeCrossings(), best = cur;
  if (!best) return 0;
  const snap = ns.map(n => ({n, x: n.x, y: n.y}));
  const bestSnap = snap.map(it => ({n: it.n, x: it.x, y: it.y}));
  const t0 = performance.now();
  const budget = budgetMs || 80;
  let k = 0;
  while (performance.now() - t0 < budget && best > 0){
    const n = ns[(Math.random()*ns.length)|0];
    const ox = n.x, oy = n.y;
    const amp = 16 + 84 * Math.max(0, 1 - (performance.now()-t0)/budget);
    n.x += (Math.random()-0.5) * amp;
    n.y += (Math.random()-0.5) * amp;
    k++;
    if (tooClose(n)){ n.x = ox; n.y = oy; continue; }
    const c = edgeCrossings();
    const T = 1.6 * Math.max(0.02, 1 - (performance.now()-t0)/budget);
    if (c <= cur || Math.random() < Math.exp((cur - c) / T)){
      cur = c;
      if (c < best){ best = c; for (let i=0;i<ns.length;i++){ bestSnap[i].x = ns[i].x; bestSnap[i].y = ns[i].y; } }
    } else { n.x = ox; n.y = oy; }
  }
  for (const it of bestSnap){ it.n.x = it.x; it.n.y = it.y; it.n.vx = it.n.vy = 0; }
  return best;
}

/* 节点安全半径：图标本体 + 角标/标签的呼吸间距（世界坐标）。
   自动布局要求：任意两节点中心距 ≥ 两者安全半径之和；连线不穿过非端点节点的安全圈。 */
function nodeClearance(n){
  // 图标本体 + 标签呼吸间距 + 均匀分布所需的额外空隙（避免节点贴成密网）
  return radius(n) + 23;
}

/* 点到线段的最短距离（用于判断连线是否压住节点） */
function pointSegDist(px, py, ax, ay, bx, by){
  const vx = bx-ax, vy = by-ay;
  const L2 = vx*vx + vy*vy;
  let t = L2 > 1e-9 ? ((px-ax)*vx + (py-ay)*vy) / L2 : 0;
  t = Math.max(0, Math.min(1, t));
  return Math.hypot(px - (ax + vx*t), py - (ay + vy*t));
}

/* 把压在一起的节点推开：按安全半径算最小间距，重叠越深推得越多，直到全部让开。 */
function resolveOverlaps(rounds, keepFixed){
  const ns = [...state.nodes.values()].filter(shown);
  if (ns.length < 2) return;
  const cap = rounds || 60;
  for (let round = 0; round < cap; round++){
    let moved = false;
    for (let i=0;i<ns.length;i++){
      const a = ns[i], ra = nodeClearance(a);
      for (let j=i+1;j<ns.length;j++){
        const b = ns[j];
        let dx = b.x-a.x, dy = b.y-a.y;
        let d = Math.sqrt(dx*dx + dy*dy);
        const need = ra + nodeClearance(b);
        if (d >= need) continue;
        if (d < 0.01){                        // 完全重合：给个确定性方向，避免永远推不开
          const ang = (i*2.399 + j*1.618) % (Math.PI*2);
          dx = Math.cos(ang); dy = Math.sin(ang); d = 1;
        }
        const push = (need - d) * 0.52;
        const ux = dx/d, uy = dy/d;
        const fa = keepFixed && a.fixed, fb = keepFixed && b.fixed;
        if (fa && fb) continue;
        if (fa){
          b.x += ux*push*2; b.y += uy*push*2;
        } else if (fb){
          a.x -= ux*push*2; a.y -= uy*push*2;
        } else {
          a.x -= ux*push; a.y -= uy*push;
          b.x += ux*push; b.y += uy*push;
        }
        a.vx = a.vy = b.vx = b.vy = 0;
        moved = true;
      }
    }
    if (!moved) break;
  }
}

/* 数一遍还有多少对节点贴在一起（比 layoutMetrics 便宜，用于收敛判断） */
function countOverlaps(){
  const ns = [...state.nodes.values()].filter(shown);
  let n = 0;
  for (let i = 0; i < ns.length; i++){
    const a = ns[i], ra = nodeClearance(a);
    for (let j = i + 1; j < ns.length; j++){
      const b = ns[j];
      const dx = b.x - a.x, dy = b.y - a.y;
      if (Math.sqrt(dx*dx + dy*dy) + 0.5 < ra + nodeClearance(b)) n++;
    }
  }
  return n;
}

/* 挤得厉害时一轮「推开」收敛不完：反复消几轮，直到不再变好为止。
   只做去重叠，不改整体结构，所以不会把排好的布局重新打散。 */
function settleOverlaps(passes){
  const max = passes || 3;
  for (let k = 0; k < max; k++){
    const before = countOverlaps();
    if (!before) return 0;
    resolveOverlaps(50, true);
    if (countOverlaps() >= before) return before;
  }
  return countOverlaps();
}

/* 连线不能从别的节点身上压过去：把压线的节点沿垂直连线方向推开，
   每轮之后再做一次节点去重叠，避免推开时又贴到别的节点。 */
function separateEdgesFromNodes(rounds){
  const ns = [...state.nodes.values()].filter(shown);
  if (ns.length < 3) return;
  const es = state.edges.slice(0, 420);
  const roundsMax = rounds || 8;
  for (let round = 0; round < roundsMax; round++){
    let moved = 0;
    for (const e of es){
      const a = state.nodes.get(e.source), b = state.nodes.get(e.target);
      if (!a || !b || !shown(a) || !shown(b)) continue;
      const vx = b.x-a.x, vy = b.y-a.y;
      const L2 = vx*vx + vy*vy;
      if (L2 < 1e-6) continue;
      const len = Math.sqrt(L2);
      const nx = -vy/len, ny = vx/len;        // 连线法向
      for (const m of ns){
        if (m === a || m === b) continue;
        const need = nodeClearance(m) + 2;
        const t = Math.max(0, Math.min(1, ((m.x-a.x)*vx + (m.y-a.y)*vy) / L2));
        const qx = a.x + vx*t, qy = a.y + vy*t;
        let dx = m.x - qx, dy = m.y - qy;
        const d = Math.hypot(dx, dy);
        if (d >= need) continue;
        let ux, uy;
        if (d < 0.01){ ux = nx; uy = ny; }    // 正好压在线上：沿法向推开
        else { ux = dx/d; uy = dy/d; }
        const push = (need - d) * 0.55;
        m.x += ux*push; m.y += uy*push;
        m.vx = m.vy = 0;
        moved++;
      }
    }
    if (!moved) break;
    resolveOverlaps(12);
  }
  resolveOverlaps(20);
}

/* 布局度量：节点重叠对数、连线压住非端点节点的条数、交叉数。
   分数按「先消重叠/压线，再消交叉」加权，autoLayout 用它挑最优的一次重启。 */
function layoutMetrics(){
  const ns = [...state.nodes.values()].filter(shown);
  let overlap = 0;
  for (let i=0;i<ns.length;i++){
    const a = ns[i], ra = nodeClearance(a);
    for (let j=i+1;j<ns.length;j++){
      const b = ns[j];
      if (Math.hypot(b.x-a.x, b.y-a.y) + 0.5 < ra + nodeClearance(b)) overlap++;
    }
  }
  let edgeHit = 0;
  const lens = [];
  for (const e of state.edges){
    const a = state.nodes.get(e.source), b = state.nodes.get(e.target);
    if (!a || !b || !shown(a) || !shown(b)) continue;
    lens.push(Math.hypot(b.x-a.x, b.y-a.y));
    for (const m of ns){
      if (m === a || m === b) continue;
      if (pointSegDist(m.x, m.y, a.x, a.y, b.x, b.y) + 0.5 < nodeClearance(m) + 2) edgeHit++;
    }
  }
  const cross = edgeCrossings();
  // 边长离散度 / 过长边 / 网格密度均匀度：用来在多次重启中挑分布最均匀的一次
  const meanLen = lens.length ? lens.reduce((s, x) => s + x, 0) / lens.length : 0;
  const lenCv = meanLen > 0 ? Math.sqrt(lens.reduce((s, x) => s + (x - meanLen) * (x - meanLen), 0) / lens.length) / meanLen : 0;
  const sortedLens = lens.slice().sort((a, b) => a - b);
  const pct = (q) => sortedLens.length ? sortedLens[Math.min(sortedLens.length - 1, Math.floor(q * (sortedLens.length - 1)))] : 0;
  const p50 = pct(0.5), p90 = pct(0.9), pMax = sortedLens.length ? sortedLens[sortedLens.length - 1] : 0;
  // 「长边」按相对中位数判：绝对阈值会让密集小图白挨罚、松散大图漏判
  const longCut = Math.max(240, p50 * 2.2);
  const longEdges = lens.filter(x => x > longCut).length;
  const stretch = p50 > 1 ? p90 / p50 : 1;
  let densityCv = 0;
  if (ns.length >= 6){
    let minx = 1e9, miny = 1e9, maxx = -1e9, maxy = -1e9;
    for (const n of ns){ minx = Math.min(minx, n.x); miny = Math.min(miny, n.y); maxx = Math.max(maxx, n.x); maxy = Math.max(maxy, n.y); }
    const bw = Math.max(1, maxx - minx), bh = Math.max(1, maxy - miny);
    const G = 6, cells = new Array(G * G).fill(0);
    for (const n of ns){
      const gx = Math.min(G - 1, Math.floor((n.x - minx) / bw * G));
      const gy = Math.min(G - 1, Math.floor((n.y - miny) / bh * G));
      cells[gy * G + gx]++;
    }
    const mean = ns.length / cells.length;
    densityCv = Math.sqrt(cells.reduce((s, c) => s + (c - mean) * (c - mean), 0) / cells.length) / Math.max(1e-6, mean);
  }
  return {
    overlap, edgeHit, cross, longEdges, lenCv, densityCv, p50, p90, pMax, stretch,
    // 重叠与连线压节点是硬伤；其次是「不均匀」（densityCv）和「一条巨长 + 其余很挤」（stretch/lenCv）
    score: overlap * 1e6 + edgeHit * 1e4 + longEdges * 700 + densityCv * 1500
         + Math.max(0, stretch - 2.2) * 900 + lenCv * 600 + cross * 0.5,
  };
}

/* 退火会把点推得很散，散到最后 fitView 只能缩到 30%，节点小得看不清。
   这里从外往内收：只要交叉没变多、节点安全间距和连线避让都还成立，就继续缩一圈。 */
function tightenLayout(){
  const ns = [...state.nodes.values()].filter(shown);
  if (ns.length < 3) return;
  const cx = ns.reduce((a,n)=>a+n.x, 0)/ns.length;
  const cy = ns.reduce((a,n)=>a+n.y, 0)/ns.length;
  const base = ns.map(n => ({n, x: n.x-cx, y: n.y-cy}));
  const put = (sc) => { for (const b of base){ b.n.x = cx + b.x*sc; b.n.y = cy + b.y*sc; b.n.vx = b.n.vy = 0; } };
  const spacingOK = () => {
    for (let i=0;i<ns.length;i++){
      const a = ns[i], ra = nodeClearance(a);
      for (let j=i+1;j<ns.length;j++){
        const b = ns[j];
        const ddx = b.x-a.x, ddy = b.y-a.y;
        if (Math.sqrt(ddx*ddx + ddy*ddy) < ra + nodeClearance(b)) return false;
      }
    }
    for (const e of state.edges){
      const a = state.nodes.get(e.source), b = state.nodes.get(e.target);
      if (!a || !b || !shown(a) || !shown(b)) continue;
      for (const m of ns){
        if (m === a || m === b) continue;
        if (pointSegDist(m.x, m.y, a.x, a.y, b.x, b.y) < nodeClearance(m) + 2) return false;
      }
    }
    return true;
  };
  const cur = edgeCrossings();
  let keep = 1;
  for (const sc of [0.95,0.9,0.85,0.8,0.75,0.7,0.65,0.6,0.55,0.5]){
    put(sc);
    if (!spacingOK()) break;
    if (edgeCrossings() > cur) break;
    keep = sc;
  }
  put(keep);
}

function autoLayout(){
  autoFit = false;
  const ns = [...state.nodes.values()].filter(shown);
  if (!ns.length){ draw(); return; }
  for (const n of ns) n.fixed = false;   // 手动「自动布局」重新排布全部节点，解除手动钉住
  const N = ns.length;
  const save = () => ns.map(n => ({n, x: n.x, y: n.y}));
  const restore = (snap) => { for (const it of snap){ it.n.x = it.x; it.n.y = it.y; it.n.vx = it.n.vy = 0; } };
  const restarts = N <= 140 ? 3 : (N <= 320 ? 2 : 1);
  let bestScore = Infinity, bestPos = save(), bestM = null;
  for (let r = 0; r < restarts; r++){
    // 1) 树状种子：扇区按子树权重分、子节点按同心带铺 —— 线长从一开始就有上界，四周密度天然均匀
    seedTreeLayout(ns, r);
    // 2) 只做局部整理（不跑长程力学，否则会把种子结构重新拉散）
    relaxLayout(N > 320 ? 70 : 120);
    // 3) 密度均衡：把仍然过密的地方推开，再消重叠
    evenDensity(N > 320 ? 4 : 7);
    resolveOverlaps(N > 320 ? 30 : 45);
    // 4) 连线不压节点，再挑一次交叉
    separateEdgesFromNodes(N > 320 ? 1 : 2);
    settleOverlaps(3);
    reduceCrossings(N > 320 ? 60 : 140);
    evenDensity(2);
    settleOverlaps(3);
    // 5) 只要间距/避让还成立就整体收紧，把空白区吃掉（图更占满窗口，文字更大）
    tightenLayout();
    const m = layoutMetrics();
    if (m.score < bestScore){ bestScore = m.score; bestPos = save(); bestM = m; }
    if (!m.score) break;
  }
  restore(bestPos);
  state.gen++;
  // 自动布局以「文字看得清」优先：适配时至少保持 100% 缩放；图再大也允许平移，
  // 想看全图可以点「适配视图」。同时限制最大缩放，别让稀疏图把连线拉得过长。
  fitView(AUTO_MIN_K, AUTO_MAX_K);
  draw();
  const overlap = bestM ? bestM.overlap : 0;
  if (overlap > 0){
    flash(`已重新布局（仍有 ${overlap} 处节点重叠，${bestM ? bestM.cross : 0} 条交叉；可再点一次或放大后微调）`);
  } else if (bestM){
    const st = bestM.p50 > 1 ? (bestM.p90 / bestM.p50).toFixed(1) : '1.0';
    flash(`已重新布局：间距均匀（边长中位 ${Math.round(bestM.p50)}px，p90/p50 ${st}×，交叉 ${bestM.cross}）`);
  } else {
    flash('已重新布局：节点间距均匀、连线长度已收紧');
  }
}

function openCtx(x, y, node){
  ctxNode = node || null;
  const items = [];
  items.push({act:'layout', icon:'✨', text:t('ctx.layout')});
  items.push({act:'fit', icon:'🔎', text:t('ctx.fit'), key:t('ctx.fitKey')});
  items.push({act:'clear', icon:'🧹', text:t('ctx.clear')});
  items.push({sep:true});
  items.push({act:'saveimg', icon:'🖼', text:t('ctx.saveimg')});
  items.push({act:'savesvg', icon:'🧩', text:t('ctx.savesvg')});
  if (node){
    items.push({sep:true});
    items.push({title: node.label});
    if (COARSE && node.kind === 'phone' && telOf(node.label))
      items.push({act:'dial', icon:'📞', text:t('ctx.dial') + ' ' + node.label});
    items.push({act:'copy', icon:'📋', text:t('ctx.copy'), key:t('ctx.copyKey')});
    const canExpand = true;
    if (node.expanded && leafChildren(node.id).length)
      items.push({act:'fold', icon:'➖', text:t('ctx.fold')});
    else if (canExpand)
      items.push({act:'expand', icon:'➕', text:t('ctx.expand')});
    items.push({act:'remove', icon:'🗑', text:t('ctx.remove'), key:t('ctx.removeKey'), danger:true});
  }
  ctxEl.innerHTML = items.map(it => it.sep
    ? '<div class="sep"></div>'
    : it.title != null
      ? `<div class="ttl">${esc(it.title)}</div>`
      : `<div class="it${it.danger?' danger':''}" data-act="${it.act}">${it.icon} ${it.text}${it.key?`<span class="k">${it.key}</span>`:''}</div>`
  ).join('');
  ctxEl.hidden = false;
  // 贴边时往回收，别飘到窗口外面
  const w = ctxEl.offsetWidth, h = ctxEl.offsetHeight;
  ctxEl.style.left = Math.max(8, Math.min(x, innerWidth - w - 8)) + 'px';
  ctxEl.style.top = Math.max(8, Math.min(y, innerHeight - h - 8)) + 'px';
}

ctxEl.addEventListener('click', ev=>{
  const it = ev.target.closest('.it');
  if (!it) return;
  const act = it.dataset.act, n = ctxNode;
  closeCtx();
  if (act === 'layout') autoLayout();
  else if (act === 'fit'){ fitViewAll(); draw(); }
  else if (act === 'clear') resetAll(false);
  else if (act === 'saveimg') saveGraphImage();
  else if (act === 'savesvg') saveGraphSVG();
  else if (act === 'dial' && n) dialNode(n.id);
  else if (act === 'copy' && n) copyNode(n);
  else if (act === 'expand' && n) selectNode(n.id);
  else if (act === 'fold' && n){
    const k = collapseLeaves(n.id);
    state.gen++; draw();
    flash(k ? t('f.collapsed', {n: k}) : t('f.nothingCollapse'));
  }
  else if (act === 'remove' && n) deleteNode(n.id);
});

addEventListener('mousedown', ev=>{
  // 触摸抬起后浏览器补发的合成 mousedown 不能把长按弹出的触摸菜单关掉
  if (Date.now() - (state.touchAt || 0) < 700) return;
  if (!ctxEl.hidden && !ctxEl.contains(ev.target)) closeCtx();
}, true);
addEventListener('touchstart', ev=>{
  if (!ctxEl.hidden && !ctxEl.contains(ev.target)) closeCtx();
}, {capture:true, passive:true});
addEventListener('wheel', ()=>{ if (!ctxEl.hidden) closeCtx(); }, {passive:true});
addEventListener('blur', closeCtx);

// macOS 的 Ctrl+单击等于右键，会被系统菜单吃掉：这里统一拦掉，改成自己的菜单
cv.addEventListener('contextmenu', ev=>{
  ev.preventDefault();
  if (state.pinch || Date.now() - (state.pinchAt || 0) < 600 || Date.now() - (state.touchAt || 0) < 700) return;
  if (Date.now() - (state.lpCtxAt || 0) < 900) return;   // 自己的长按菜单已经弹过，别重复弹
  const r = cv.getBoundingClientRect();
  const n = pick(ev.clientX - r.left, ev.clientY - r.top);
  // 手机上长按：安卓会先甩一个 contextmenu 过来，统一转成节点/画布菜单
  if (COARSE){
    state.lpCtxAt = Date.now();
    lpCancel();
    if (touchG){
      if (touchG.holdTimer){ clearTimeout(touchG.holdTimer); touchG.holdTimer = 0; }
      touchG.held = true;
      touchG.menuOpened = true;
    }
    state.hover = null;
    document.getElementById('tip').style.display = 'none';
    draw();
  }
  openCtx(ev.clientX, ev.clientY, n);
});

cv.addEventListener('dblclick', ev=>{
  if (state.mode === '3d') return;      // 三维的视野由拖动/滚轮控制，双击不抢
  const r = cv.getBoundingClientRect();
  const n = pick(ev.clientX-r.left, ev.clientY-r.top);
  if (n){ fitNode(n); }
});

cv.addEventListener('wheel', ev=>{
  ev.preventDefault();
  const r = cv.getBoundingClientRect();
  const mx = ev.clientX-r.left, my = ev.clientY-r.top;
  if (state.mode === '3d'){
    // 三维里滚轮就是缩放这颗球：0.35×（整颗塞进屏）到 4×（钻到球里看细节）
    state.r3.zoom = Math.max(0.35, Math.min(4, state.r3.zoom * (ev.deltaY < 0 ? 1.12 : 0.89)));
    draw();
    return;
  }
  const before = toWorld(mx,my);
  const k = Math.min(3, Math.max(0.15, state.view.k * (ev.deltaY < 0 ? 1.1 : 0.9)));
  state.view.k = k;
  state.fitted = false;
  state.view.x = mx - before.x*k;
  state.view.y = my - before.y*k;
  draw();
}, {passive:false});

/* 自动布局后的取景缩放范围：文字（11px）至少 100% 才看得清；上限防止小图放大过头 */
const AUTO_MIN_K = 1, AUTO_MAX_K = 1.6;

function fitView(minK, maxK){
  if (minK === undefined) minK = state.fitMinK || 0;
  else state.fitMinK = minK;
  if (maxK === undefined) maxK = state.fitMaxK || 0;
  else state.fitMaxK = maxK;
  if (state.mode === '3d'){
    state.r3 = { yaw: 0.55, pitch: -0.30, zoom: 1 };
    draw();
    return;
  }
  const ns = [...state.nodes.values()].filter(shown);
  if (!ns.length || W <= 0 || H <= 0) return;
  let minx=1e9,miny=1e9,maxx=-1e9,maxy=-1e9;
  for (const n of ns){
    const e = extentOf(n.kind, radius(n)) + 4;
    minx=Math.min(minx,n.x-e); miny=Math.min(miny,n.y-e);
    maxx=Math.max(maxx,n.x+e); maxy=Math.max(maxy,n.y+e);
  }
  // 边距随窗口自适应、尽量让图形占满窗口：小屏只留很窄的安全边，大屏也收紧
  const pad = Math.round(Math.max(10, Math.min(28, Math.min(W, H) * 0.035)));
  const spanX = Math.max(1, maxx-minx), spanY = Math.max(1, maxy-miny);
  const fitK = Math.min((W-pad*2)/spanX, (H-pad*2)/spanY);
  let k = Math.min(4, Math.max(0.12, fitK));
  if (minK && k < minK) k = Math.min(4, minK);
  if (maxK && k > maxK) k = Math.max(0.12, maxK);
  state.view.k = k; state.fitted = true;
  state.view.x = W/2 - (minx+maxx)/2*k;
  state.view.y = H/2 - (miny+maxy)/2*k;
  draw();
}

/* 显式「适配视图」：不受自动布局的可读缩放下限约束，完整显示整张图 */
function fitViewAll(){
  state.fitMinK = 0;
  state.fitMaxK = 0;
  fitView(0, 0);
}

function fitNode(n){
  state.view.k = 1.3;
  state.view.x = W/2 - n.x*1.3;
  state.view.y = H/2 - n.y*1.3;
  draw();
}

/* ---------- 初始化 ---------- */
function toggleKind(k){
  if (state.kinds.has(k)) state.kinds.delete(k); else state.kinds.add(k);
  saveViewPrefs();
  renderKinds();
  renderLegend();
  // 服务端按 kinds 取邻居：换类型后重查一次，隐藏的类型才不会白占 fanout 名额
  if (state.lastQuery && state.lastQuery.trim()) { doSearch(state.lastQuery); return; }
  draw();
}

function renderKinds(){
  const el = document.getElementById('kinds');
  el.innerHTML = Object.entries(KIND).map(([k,v])=>
    `<button class="k ${state.kinds.has(k)?'on':'off'}" data-k="${k}" title="${kindLabel(k)}">${iconHTML(k,14)}<span class="t">${kindLabel(k)}</span></button>`).join('')
    + `<button class="k strict ${state.strict?'on':'off'}" id="strictBtn" title="${t('kinds.strictTitle')}">${t('strict')}</button>`;
  el.querySelectorAll('.k[data-k]').forEach(b=>{
    b.onclick = ()=> toggleKind(b.dataset.k);
  });
  document.getElementById('strictBtn').onclick = ()=>{
    state.strict = !state.strict;
    saveViewPrefs();
    renderKinds();
    draw();
  };
  // 顶栏按钮只显示数量，省地方
  const n = document.getElementById('kindsN');
  if (n) n.textContent = state.kinds.size;
}

/* 性别 / 年龄范围 / 归属地筛选面板：渲染顶栏徽标与弹层里的选中态 */
function renderFilter(){
  const box = document.getElementById('sexChips');
  if (box){
    box.querySelectorAll('button').forEach(b=>{
      const on = (b.dataset.sex || '') === (state.filterSex || '');
      b.classList.toggle('on', on);
      b.classList.toggle('off', !on);
    });
  }
  const chk = document.getElementById('ageOn');
  if (chk) chk.checked = !!state.filterAgeOn;
  const mi = document.getElementById('minAge');
  if (mi){
    if (document.activeElement !== mi) mi.value = state.filterMinAge == null ? '' : String(state.filterMinAge);
    mi.disabled = !state.filterAgeOn;
  }
  const ma = document.getElementById('maxAge');
  if (ma){
    if (document.activeElement !== ma) ma.value = state.filterMaxAge == null ? '' : String(state.filterMaxAge);
    ma.disabled = !state.filterAgeOn;
  }
  const rg = document.getElementById('regFilter');
  if (rg && document.activeElement !== rg) rg.value = state.filterRegion || '';
  const badge = document.getElementById('filterN');
  if (badge){
    let s = '';
    if (state.filterSex) s += (state.filterSex === 'male' ? '♂' : '♀');
    if (ageFilterOn()){
      if (state.filterMinAge != null && state.filterMaxAge != null) s += (s ? ' ' : '') + state.filterMinAge + '-' + state.filterMaxAge;
      else if (state.filterMinAge != null) s += (s ? ' ' : '') + '≥' + state.filterMinAge;
      else if (state.filterMaxAge != null) s += (s ? ' ' : '') + '≤' + state.filterMaxAge;
    }
    const toks = regionTokens();
    if (toks.length) s += (s ? ' ' : '') + '📍' + toks.join('/');
    badge.textContent = s;
    badge.classList.toggle('on-badge', filterActive());
  }
  const btn = document.getElementById('filterBtn');
  if (btn) btn.classList.toggle('active', filterActive());
}
/* 空串 / 非数字 / 负数都当「不限」；超过 130 岁按 130 封顶 */
function parseAgeInput(v){
  if (v === '' || v == null) return null;
  const n = Number(v);
  if (!Number.isFinite(n) || n < 0) return null;
  return Math.min(130, Math.round(n));
}
/* 筛选条件变了：条件由后台执行，当前有查询词就带新条件重查一次；没查询词时只需重画 */
function refreshForFilterChange(){
  if (state.lastQuery && state.lastQuery.trim()) doSearch(state.lastQuery);
  else draw();
}
function setFilterSex(sex){
  state.filterSex = sex || null;
  saveFilterPrefs(); renderFilter(); refreshForFilterChange();
}
function setFilterAgeOn(on){
  state.filterAgeOn = !!on;
  // 勾选时若年龄段被清空了，补回默认 15~25
  if (state.filterAgeOn && state.filterMinAge == null && state.filterMaxAge == null){
    state.filterMinAge = 15; state.filterMaxAge = 25;
  }
  saveFilterPrefs(); renderFilter(); refreshForFilterChange();
}
function setFilterMinAge(v){
  state.filterMinAge = parseAgeInput(v);
  saveFilterPrefs(); renderFilter(); refreshForFilterChange();
}
function setFilterMaxAge(v){
  state.filterMaxAge = parseAgeInput(v);
  saveFilterPrefs(); renderFilter(); refreshForFilterChange();
}
function setFilterRegion(v){
  const next = String(v || '').trim();
  if (next === (state.filterRegion || '')) return;
  state.filterRegion = next;
  saveFilterPrefs(); renderFilter(); refreshForFilterChange();
}
function resetFilter(){
  state.filterSex = null;
  state.filterAgeOn = false;
  state.filterMinAge = 15; state.filterMaxAge = 25;
  state.filterRegion = '';
  saveFilterPrefs(); renderFilter(); refreshForFilterChange();
}
/* 筛选面板：悬停展开，点击钉住（钉住后鼠标移开也不收起）。
   open 省略时按当前可见状态取反；pin=true/false 可显式改「钉住」状态。 */
function openFilter(open, pin){
  const pop = document.getElementById('filterPop');
  const btn = document.getElementById('filterBtn');
  if (!pop || !btn) return;
  if (pin === false) state.filterPinned = false;
  if (pin === true) state.filterPinned = true;
  const show = open === undefined ? pop.hidden : (open || state.filterPinned);
  pop.hidden = !show;
  btn.classList.toggle('on', !pop.hidden);
}
/* 悬停与「面板内→外」经过按钮下方那道 8px 缝时，用一小段延时兜底，
   避免鼠标还没挪进面板就先被 mouseleave 收掉；透明桥接见 #filterPop::before。 */
let _filterHideT = 0;
function filterHoverIn(){
  clearTimeout(_filterHideT);
  openFilter(true);
}
function filterHoverOut(){
  clearTimeout(_filterHideT);
  if (state.filterPinned) return;
  _filterHideT = setTimeout(()=>{ if (!state.filterPinned) openFilter(false); }, 140);
}

/* 类型面板：默认收起，点 🏷 才展开 */
function openKinds(open){
  const pop = document.getElementById('kindsPop');
  if (!pop) return;
  pop.hidden = open === undefined ? !pop.hidden : !open;
  document.getElementById('kindsBtn').classList.toggle('on', !pop.hidden);
}
document.addEventListener('click', ev=>{
  const pop = document.getElementById('kindsPop');
  if (!pop || pop.hidden) return;
  if (ev.target.closest('#kindsPop') || ev.target.closest('#kindsBtn')) return;
  openKinds(false);
});
document.addEventListener('click', ev=>{
  const pop = document.getElementById('filterPop');
  if (!pop || pop.hidden) return;
  if (ev.target.closest('#filterPop') || ev.target.closest('#filterBtn')) return;
  clearTimeout(_filterHideT);
  openFilter(false, false);   // 点面板以外：收起并解除钉住
});
/* ---------- 连按两次 Ctrl 清空 ----------
   清画布、清命中面板、清输入框，地址栏里的 ?q= 也一起去掉。
   判定为"轻点两下"而不是"按住 Ctrl"：每次按下到松开 <350ms、期间没按别的键、
   期间没按鼠标（Ctrl+点击是复制文本，不能误判成清空），两次之间 <450ms。 */
let _ctrlDownAt = 0, _ctrlDirty = false, _ctrlTap = 0;
function resetAll(focusBox = true){
  const box = document.getElementById('q');
  if (box) box.value = '';
  state.lastQuery = '';
  clearGraph();
  const u = new URL(location.href);
  if (u.searchParams.has('q') || u.searchParams.has('seed')){
    u.searchParams.delete('q');
    u.searchParams.delete('seed');
    history.replaceState(null, '', u);
  }
  // 清空后输入框会回到页面中央：等一帧布局落定再聚焦，避免跳动；移动端菜单清空不弹键盘
  if (focusBox) requestAnimationFrame(()=>{
    if (!box) return;
    try{ box.focus({preventScroll:true}); }catch(e){ box.focus(); }
  });
  flash(t('f.cleared'));
}
document.addEventListener('keydown', ev=>{
  if (ev.key !== 'Control'){ if (_ctrlDownAt) _ctrlDirty = true; return; }
  if (ev.repeat) return;                  // 按住不放产生的重复事件不算第二次
  _ctrlDownAt = Date.now();
  _ctrlDirty = false;
}, true);
document.addEventListener('mouseup', ()=>{ if (_ctrlDownAt) _ctrlDirty = true; }, true);
document.addEventListener('keyup', ev=>{
  if (ev.key !== 'Control') return;
  const downAt = _ctrlDownAt;
  _ctrlDownAt = 0;
  if (!downAt || _ctrlDirty || Date.now() - downAt > 350){ _ctrlTap = 0; return; }
  const now = Date.now();
  if (_ctrlTap && now - _ctrlTap < 450){ _ctrlTap = 0; resetAll(); }
  else _ctrlTap = now;
}, true);

document.addEventListener('keydown', ev=>{
  const tag = (ev.target.tagName || '').toLowerCase();
  if (tag === 'input' || tag === 'textarea') return;
  if (ev.key === 'Escape') { openKinds(false); openInfo(false, false); clearTimeout(_filterHideT); openFilter(false, false); closeCtx(); return; }
  if (ev.key === 't' || ev.key === 'T') { ev.preventDefault(); openKinds(); }
  if (ev.key === 'i' || ev.key === 'I') { ev.preventDefault(); openInfo(!state.infoPinned, !state.infoPinned); }
  if (ev.key === '3') { ev.preventDefault(); setMode3D(state.mode !== '3d'); }
});

function renderLegend(){
  const el = document.getElementById('legend');
  el.innerHTML = Object.entries(KIND).map(([k,v])=>
    `<div class="li${state.kinds.has(k)?'':' off'}" data-k="${k}">${shapeSVG(k, v.color, 14)}${kindLabel(k)}</div>`).join('');
  el.querySelectorAll('.li').forEach(li=>{
    li.onclick = ()=> toggleKind(li.dataset.k);
  });
}

window.__pii = { state, doSearch, expand, selectNode, fitView, draw, copyText, saveGraphImage, saveGraphSVG, togglePanel, panels };

/* ---------- 登录 / 退出 ---------- */
function showLogin(){
  const m = document.getElementById('loginMask');
  m.hidden = false;
  document.getElementById('lgPass').value = '';
  document.getElementById('lgErr').textContent = '';
  setTimeout(()=>document.getElementById('lgUser').focus(), 30);
}
function hideLogin(){ document.getElementById('loginMask').hidden = true; }

document.getElementById('loginForm').addEventListener('submit', async ev=>{
  ev.preventDefault();
  const err = document.getElementById('lgErr');
  const btn = ev.target.querySelector('button[type=submit]');
  err.textContent = '';
  btn.disabled = true;
  try{
    await jpost('/api/login', {
      name: document.getElementById('lgUser').value.trim(),
      password: document.getElementById('lgPass').value,
    });
    hideLogin();
    // 登录后整页重载：权限、统计、图例一次性按新帐号初始化，避免残留上一位用户的状态
    location.reload();
  }catch(e){
    err.textContent = e.message;
    btn.disabled = false;
  }
});

function renderUserbox(){
  const box = document.getElementById('userbox');
  if (!ME) return;
  const admin = ME.role === 'admin';
  const n = (ME.allow || []).length;
  box.innerHTML =
    `<div class="ub-head"><span class="ic">👤</span><span class="who">${esc(ME.name)}<span class="ub-role">(${admin ? t('u.admin') : t('u.allow', {n})})</span></span></div>` +
    (admin ? `<button id="btnUsers" class="navitem" title="${t('users.manageTitle')}"><span class="ic">👤</span><span class="tx">${t('u.users')}</span></button>` : '') +
    (admin ? `<button id="btnSecurity" class="navitem" title="${t('sec.manageTitle')}"><span class="ic">🛡</span><span class="tx">${t('u.security')}</span></button>` : '');
  // 退出固定放在菜单最后一项
  const foot = document.getElementById('userfoot');
  if (foot) foot.innerHTML =
    `<button id="btnLogout" class="navitem" title="${t('u.logoutTitle')}"><span class="ic">⏻</span><span class="tx">${t('u.logout')}</span></button>`;
  const bu = document.getElementById('btnUsers');
  if (bu) bu.onclick = openUsers;
  const bs = document.getElementById('btnSecurity');
  if (bs) bs.onclick = openSecurity;
  document.getElementById('btnLogout').onclick = async ()=>{
    // 退出登录就不要再把"上一个人的通话卡片"留在本地
    if (typeof callsCacheDrop === 'function') callsCacheDrop();
    try{ await jpost('/api/logout'); }catch(e){}
    location.reload();
  };
}

/* ---------- 管理员：帐号管理 ---------- */
let USER_CACHE = {};

function openUsers(){
  document.getElementById('usersMask').hidden = false;
  document.getElementById('usersErr').textContent = '';
  loadUsers();
}

document.getElementById('usersClose').onclick = ()=>{ document.getElementById('usersMask').hidden = true; };
document.getElementById('usersMask').addEventListener('click', ev=>{
  if (ev.target.id === 'usersMask') ev.currentTarget.hidden = true;
});

async function loadUsers(){
  const el = document.getElementById('usersList');
  el.textContent = t('users.loading');
  try{
    const d = await api('/api/users');
    const users = d.users || [];
    USER_CACHE = {};
    for (const u of users) USER_CACHE[u.name] = (u.allow||[]).join(',');
    el.innerHTML = `<table class="users"><thead><tr><th>${t('users.colAccount')}</th><th>${t('users.colRole')}</th><th>${t('users.colAllowed')}</th><th>${t('users.colCreated')}</th><th></th></tr></thead><tbody>` +
      users.map(u=>`<tr>
        <td>${esc(u.name)}</td>
        <td class="${u.role==='admin'?'role':''}">${u.role==='admin'?t('users.admin'):t('users.user')}</td>
        <td class="k">${u.role==='admin'?t('users.all'):esc((u.allow||[]).join(' , '))}</td>
        <td>${esc(u.created||'')}</td>
        <td class="ops">
          <button data-act="pwd" data-name="${esc(u.name)}">${t('users.pwd')}</button>
          ${u.role==='admin'?'':`<button data-act="allow" data-name="${esc(u.name)}">${t('users.allowEdit')}</button>`}
          ${u.role==='admin'?'':`<button data-act="del" data-name="${esc(u.name)}">${t('users.del')}</button>`}
        </td></tr>`).join('') + '</tbody></table>';
    el.querySelectorAll('button[data-act]').forEach(b=>{
      b.onclick = ()=> userAction(b.dataset.act, b.dataset.name);
    });
  }catch(e){ el.textContent = t('users.loadFail') + e.message; }
}

async function userAction(act, name){
  const err = document.getElementById('usersErr');
  err.textContent = '';
  try{
    if (act === 'pwd'){
      const p = prompt(t('users.pwdPrompt', {name}));
      if (!p) return;
      await jpost(`/api/users/${encodeURIComponent(name)}/password`, {password: p});
      flash(t('users.pwdUpdated', {name}));
    } else if (act === 'del'){
      if (!confirm(t('users.delConfirm', {name}))) return;
      await jpost(`/api/users/${encodeURIComponent(name)}`, null, 'DELETE');
      flash(t('users.deleted', {name}));
    } else if (act === 'allow'){
      const p = prompt(t('users.allowPrompt', {name}), USER_CACHE[name] || '');
      if (!p) return;
      const allow = p.split(/[,，\s]+/).filter(Boolean);
      await jpost(`/api/users/${encodeURIComponent(name)}/allow`, {allow});
      flash(t('users.allowUpdated', {name}));
    }
    loadUsers();
  }catch(e){ err.textContent = e.message; }
}

document.getElementById('addUserForm').addEventListener('submit', async ev=>{
  ev.preventDefault();
  const err = document.getElementById('usersErr');
  err.textContent = '';
  const name = document.getElementById('nuName').value.trim();
  const password = document.getElementById('nuPass').value;
  const allow = document.getElementById('nuAllow').value.split(/[,，\s]+/).filter(Boolean);
  if (!allow.length){ err.textContent = t('users.allowRequired'); return; }
  try{
    await jpost('/api/users', {name, password, allow});
    document.getElementById('nuName').value = '';
    document.getElementById('nuPass').value = '';
    document.getElementById('nuAllow').value = '';
    flash(t('users.added', {name}));
    loadUsers();
  }catch(e){ err.textContent = e.message; }
});

/* ---------- 管理员：安全中心（IP 黑名单） ---------- */
function blockKindLabel(k){
  return k === 'brute' ? t('sec.kBrute')
       : k === 'attack' ? t('sec.kAttack')
       : k === 'manual' ? t('sec.kManual')
       : (k || '');
}

function fmtTime(sec){
  if (!sec) return '—';
  const d = new Date(sec * 1000);
  const p = n => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${p(d.getMonth()+1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
}
function fmtUntil(sec){
  if (!sec) return t('sec.perm');
  const left = sec - Math.floor(Date.now() / 1000);
  if (left <= 0) return t('sec.expired');
  const days = Math.floor(left / 86400);
  const hours = Math.floor((left % 86400) / 3600);
  return t(days ? 'sec.untilDays' : 'sec.untilHours', {n: days || hours, t: fmtTime(sec)});
}

function openSecurity(){
  document.getElementById('secMask').hidden = false;
  document.getElementById('secErr').textContent = '';
  loadSecurity();
}
document.getElementById('secClose').onclick = ()=>{ document.getElementById('secMask').hidden = true; };
document.getElementById('secMask').addEventListener('click', ev=>{
  if (ev.target.id === 'secMask') ev.currentTarget.hidden = true;
});

async function loadSecurity(){
  const list = document.getElementById('secList');
  try{
    const d = await api('/api/security/blocks');
    const ad = d.attack_days ? t('sec.attackDays', {n: d.attack_days}) : t('sec.permLower');
    document.getElementById('secYou').innerHTML =
      `${t('sec.currentIp')}<b>${esc(d.you || t('sec.unknown'))}</b>` +
      `<span style="color:var(--dim)">${t('sec.cfNote')}</span>`;
    const pol = document.getElementById('secPolicy');
    pol.innerHTML =
      `<span>${t('sec.wrongTries')} <b>${d.max_fail}</b> ${t('sec.nextBlock')} <b>${d.fail_days}</b> ${t('sec.daysUnit')}</span>` +
      `<span>${t('sec.attackNext')} <b>${ad}</b></span>` +
      `<span>${t('sec.currentBlocked')} <b>${(d.blocks||[]).length}</b> ${t('sec.blockCountUnit')}</span>` +
      `<span title="${esc(d.path||'')}">${t('sec.storeNote')}</span>`;
    const blocks = d.blocks || [];
    if (!blocks.length){
      list.innerHTML = `<table class="users"><tbody><tr class="empty"><td>${t('sec.noBlocks')}</td></tr></tbody></table>`;
      return;
    }
    list.innerHTML = `<table class="users"><thead><tr>
        <th>IP</th><th>${t('sec.colType')}</th><th>${t('sec.colReason')}</th><th>${t('d.hits')}</th><th>${t('sec.colBlockedAt')}</th><th>${t('sec.colRemaining')}</th><th></th>
      </tr></thead><tbody>` + blocks.map(b=>`<tr>
        <td class="mono">${esc(b.ip)}</td>
        <td class="kind ${'kind-'+(b.kind||'')}">${esc(blockKindLabel(b.kind))}</td>
        <td class="why">${esc(b.reason||'')}</td>
        <td class="mono">${b.hits||1}</td>
        <td class="mono">${fmtTime(b.created)}</td>
        <td class="mono">${fmtUntil(b.until)}</td>
        <td class="ops"><button data-unblock="${esc(b.ip)}">${t('sec.unblock')}</button></td>
      </tr>`).join('') + '</tbody></table>';
    list.querySelectorAll('button[data-unblock]').forEach(btn=>{
      btn.onclick = ()=> unblockIp(btn.dataset.unblock);
    });
  }catch(e){
    list.textContent = t('sec.loadFail') + e.message;
  }
}

async function unblockIp(ip){
  const err = document.getElementById('secErr');
  err.textContent = '';
  try{
    await jpost('/api/security/unblock', { ip });
    flash(t('sec.unblocked', {ip}));
    loadSecurity();
  }catch(e){ err.textContent = e.message; }
}

document.getElementById('secBlockForm').addEventListener('submit', async ev=>{
  ev.preventDefault();
  const err = document.getElementById('secErr');
  err.textContent = '';
  const ip = document.getElementById('sbIp').value.trim();
  const days = Number(document.getElementById('sbDays').value || 0);
  const reason = document.getElementById('sbReason').value.trim();
  if (!ip) return;
  try{
    await jpost('/api/security/block', { ip, days, reason });
    document.getElementById('sbIp').value = '';
    document.getElementById('sbReason').value = '';
    flash(t('sec.blocked', {ip}));
    loadSecurity();
  }catch(e){ err.textContent = e.message; }
});

/* ---------- 来电联动：本机直连 + 指定帐号才拿得到「刚响过的来电」 ---------- */
/* 后端把三个条件都判完了（回环直连 / 帐号 / 窗口内），前端只负责：
   轮询 → 冒一条提示 → 自动查一次。拿不到（on:false）就彻底停轮询，
   不给远端访问留下任何多余请求。 */
/* ---------- 最近来电卡片 ----------
   服务端只在「127.0.0.1 直连 + 指定帐号」时才回 on:true 并带上号码，
   其余情况（隧道转发 / 别的帐号 / 关掉了）连号码都拿不到，这里直接停轮询。
   每张卡片：来电时间 / 姓名(年龄) / 电话(可拷贝) / 地址；新来电排在最前面并自动查一次。 */
const CALLS = { timer: 0, closed: false, on: false, seen: '', got: false, sig: '', err: '', fresh: '', stale: false, last: [], hidden: {}, skipped: null };
const CALLS_LIMIT = 10;

/* 本地缓存：同一台机器的同一个帐号，刷新（含强制刷新）时先把上次的卡片直接画出来，
   不再立刻跑一次「读通话记录 + 10 次图查询」。指纹错了（换帐号）或过期就整份丢掉。 */
const CALLS_CACHE_KEY = 'pii.calls.cache';
const CALLS_CACHE_TTL = 12 * 3600 * 1000;

function callsWho(){
  // 只有本机直连才配谈缓存：走域名（cloudflared 隧道）进来的这一页永远不缓存、也不读缓存
  const h = location.hostname;
  const local = h === '127.0.0.1' || h === 'localhost' || h === '::1' || h === '[::1]';
  if (!local) return '';
  const who = (typeof ME !== 'undefined' && ME && ME.name) ? ME.name : '';
  return who ? `loopback|${who}` : '';
}

function callsCacheLoad(){
  try{
    const who = callsWho();
    if (!who) return null;
    const o = JSON.parse(localStorage.getItem(CALLS_CACHE_KEY) || 'null');
    if (!o || o.v !== 1 || o.who !== who) return null;
    if (!(Date.now() - o.at < CALLS_CACHE_TTL)) return null;
    // 只认自己写进去的形状，脏了就当成没有
    return Array.isArray(o.calls) ? o.calls : null;
  }catch(e){ return null; }
}

function callsCacheSave(list){
  const who = callsWho();
  if (!who) return;
  try{
    localStorage.setItem(CALLS_CACHE_KEY, JSON.stringify({ v: 1, who, at: Date.now(), calls: list }));
  }catch(e){}
}

function callsCacheDrop(){
  try{ localStorage.removeItem(CALLS_CACHE_KEY); }catch(e){}
}

/* 手工删掉的卡片：按「号码 → 被删的那通电话的时间」记在本机，
   刷新后同一通电话不再出现；同一号码有新来电（时间更新）就重新显示。
   和其它缓存一样绑 loopback|<帐号>，30 天没动过就自己过期。 */
const CALLS_HIDE_KEY = 'pii.calls.hidden';
const CALLS_HIDE_TTL = 30 * 24 * 3600 * 1000;

function callsHiddenLoad(){
  CALLS.hidden = {};
  try{
    const who = callsWho();
    if (!who) return;
    const o = JSON.parse(localStorage.getItem(CALLS_HIDE_KEY) || 'null');
    if (!o || o.v !== 1 || o.who !== who || !o.map) return;
    const now = Date.now();
    for (const [k, v] of Object.entries(o.map)){
      if (v && now - (v.ts || 0) < CALLS_HIDE_TTL) CALLS.hidden[k] = v;
    }
  }catch(e){ CALLS.hidden = {}; }
}

function callsHiddenSave(){
  const who = callsWho();
  if (!who) return;
  try{
    localStorage.setItem(CALLS_HIDE_KEY, JSON.stringify({ v: 1, who, map: CALLS.hidden }));
  }catch(e){}
}

/* 过滤掉手工删掉的；同号码来了更新的电话就把那条删除记录清掉 */
function callsVisible(list){
  let dirty = false;
  const out = list.filter(c => {
    const h = CALLS.hidden[c.phone];
    if (!h) return true;
    if (c.at > h.at){ delete CALLS.hidden[c.phone]; dirty = true; return true; }
    return false;
  });
  if (dirty) callsHiddenSave();
  return out;
}

function callsPanel(){ return document.getElementById('callcards'); }

function callsHide(){
  const el = callsPanel();
  if (el) el.hidden = true;
}

/* 一张卡片。c.at_str 已经是本地时区的 `YYYY-MM-DD HH:MM:SS`，前端不再算时区。 */
function callCard(c, fresh){
  const div = document.createElement('div');
  div.className = 'cc-card' + (c.current ? ' cur' : '') + (fresh ? ' fresh' : '');
  div.dataset.q = c.query;
  div.title = t('calls.openTitle');
  const name = c.name
    ? `<span class="cc-name">${esc(c.name)}</span>`
    : `<span class="cc-miss">${esc(t('calls.noName'))}</span>`;
  const age = c.age != null ? `<span class="cc-age">${esc(t('calls.age', { n: c.age }))}</span>` : '';
  const more = c.others > 0 ? `<span class="cc-ago">+${c.others}</span>` : '';
  const addr = c.address
    ? `<span class="cc-addr" title="${esc(c.address)}">${esc(c.address)}</span>`
    : `<span class="cc-miss">${esc(c.matched ? t('calls.noAddr') : t('calls.noHit'))}</span>`;
  const cur = c.current ? `<span class="cc-cur">${esc(t('calls.now'))}</span>` : '';
  div.innerHTML =
    `<div class="cc-r"><span class="cc-k">${esc(t('calls.time'))}</span>` +
      `<span class="cc-v">${esc(c.at_str || '')}</span>${cur}</div>` +
    `<div class="cc-r"><span class="cc-k">${esc(t('calls.name'))}</span>${name}${age}${more}</div>` +
    `<div class="cc-r"><span class="cc-k">${esc(t('calls.phone'))}</span>` +
      `<span class="cc-phone">${esc(c.phone)}</span>` +
      `<button class="cc-cp" type="button" title="${esc(t('calls.copy'))}" aria-label="${esc(t('calls.copy'))}">⧉</button></div>` +
    `<div class="cc-r"><span class="cc-k">${esc(t('calls.addr'))}</span>${addr}</div>` +
    `<button class="cc-del" type="button" title="${esc(t('calls.del'))}" aria-label="${esc(t('calls.del'))}">✕</button>`;
  const cp = div.querySelector('.cc-cp');
  cp.addEventListener('click', async ev => {
    ev.stopPropagation();
    const ok = await copyText(c.phone);
    flash(ok ? t('calls.copied') + c.phone : (t('copy.fail') || '×'));
  });
  const del = div.querySelector('.cc-del');
  del.addEventListener('click', ev => {
    ev.stopPropagation();
    // 只干掉"这一通"：同号码再来电会重新出现
    CALLS.hidden[c.phone] = { at: c.at, ts: Date.now() };
    if (callsWho()) callsHiddenSave();
    CALLS.last = CALLS.last.filter(x => !(x.phone === c.phone && x.at === c.at));
    CALLS.sig = '';   // 让下一轮轮询按新列表重算
    callsRender(callsVisible(CALLS.last));
  });
  div.addEventListener('click', () => { if (c.query) doSearch(c.query); });
  return div;
}

function callsRender(list, stale){
  const panel = callsPanel();
  const box = document.getElementById('ccList');
  const note = document.getElementById('ccNote');
  if (!panel || !box) return;
  CALLS.stale = !!stale;
  box.textContent = '';
  if (!list.length){
    const d = document.createElement('div');
    d.className = 'cc-empty';
    d.textContent = t('calls.empty');
    box.appendChild(d);
  } else {
    for (const c of list) box.appendChild(callCard(c, CALLS.fresh === `${c.query}@${c.at}`));
  }
  CALLS.fresh = '';
  const n = document.getElementById('ccN');
  if (n) n.textContent = list.length ? t('calls.n', { n: list.length }) : '';
  // 缓存态加一个"缓存"小标：一眼能看出这些卡片还没经过本轮的重新分析
  let tag = document.getElementById('ccStale');
  if (stale){
    if (!tag && n && n.parentNode){
      tag = document.createElement('span');
      tag.id = 'ccStale';
      tag.className = 'cc-stale';
      n.parentNode.insertBefore(tag, n.nextSibling);
    }
    if (tag) tag.textContent = t('calls.cached');
  } else if (tag){
    tag.remove();
  }
  if (note){
    const sk = CALLS.skipped;
    const extra = (sk && (sk.nonMobile || sk.noPerson))
      ? ' · ' + t('calls.skipped', { nonMobile: sk.nonMobile || 0, noPerson: sk.noPerson || 0 })
      : '';
    note.textContent = t('calls.note') + extra;
  }
  panel.hidden = false;
}

/* 读不到通话库时，把原因直接摆在卡片区里——只 flash 一下太容易被忽略，
   用户会以为"没有来电"或"功能没生效"。已有卡片（含缓存）时不动它们。 */
function callsNotice(msg){
  const panel = callsPanel();
  const box = document.getElementById('ccList');
  if (!panel || !box) return;
  if (box.querySelector('.cc-card')) return;
  box.textContent = '';
  const d = document.createElement('div');
  d.className = 'cc-empty cc-warn';
  d.textContent = msg;
  box.appendChild(d);
  const n = document.getElementById('ccN');
  if (n) n.textContent = '';
  panel.hidden = false;
}

async function pollCalls(){
  clearTimeout(CALLS.timer);
  if (CALLS.closed) return;
  let d;
  try{
    d = await api('/api/calls?limit=' + CALLS_LIMIT);
  }catch(e){
    if (e && /未登录|unauthorized/i.test(e.message || '')) return;  // 掉登录了：等重新登录后整页重载
    CALLS.timer = setTimeout(pollCalls, 8000);
    return;
  }
  if (!d || d.on !== true){
    // 隧道转发 / 别的帐号 / 服务端关掉了：这一页不该有号码，本地缓存也一起扔掉
    callsCacheDrop();
    return;
  }
  CALLS.on = true;
  CALLS.skipped = d.skipped || null;
  const list = d.calls || [];
  if (d.error){
    // 读不到通话记录库（多半是没给完全磁盘访问权限）：说一次就好，别铺一个空面板骗人。
    // 已经用缓存画出来的卡片留着（标着"缓存"），别把用户眼前的列表也清掉。
    if (d.error !== CALLS.err){
      CALLS.err = d.error;
      flash(t('calls.err') + d.error);
      callsNotice(t('calls.locked', { err: d.error }));
    }
    CALLS.timer = setTimeout(pollCalls, 15000);
    return;
  }
  // 只按"会变的字段"判重：ago 这种每轮都变的字段不参与，否则每 5 秒重画一次
  const sig = JSON.stringify(list.map(c => [c.phone, c.at, c.name, c.age, c.address, c.others, c.matched, c.current]));
  const top = list[0];
  const topKey = top ? `${top.query}@${top.at}` : '';
  CALLS.last = list;
  callsCacheSave(list);
  if (!CALLS.got){
    // 首次拿到：把历史列表铺出来，但不劫持用户当前的查询
    CALLS.got = true;
    CALLS.seen = topKey;
    CALLS.sig = sig;
    // 之前可能已经用缓存画过一版：这里无条件重画一次，把"缓存"标摘掉
    callsRender(list);
    CALLS.timer = setTimeout(pollCalls, 5000);
    return;
  } else if (topKey && topKey !== CALLS.seen){
    // 新来电：置顶 + 标"来电中" + 立刻查一次
    CALLS.seen = topKey;
    CALLS.fresh = topKey;
    callsRender(callsVisible(list));
    CALLS.sig = sig;
    if (top.query) doSearch(top.query);
    CALLS.timer = setTimeout(pollCalls, 5000);
    return;
  }
  if (sig !== CALLS.sig){
    CALLS.sig = sig;
    callsRender(callsVisible(list));
  } else if (document.getElementById('callcards').hidden){
    document.getElementById('callcards').hidden = false;
  }
  CALLS.timer = setTimeout(pollCalls, 5000);
}

(function bindCalls(){
  const panel = callsPanel();
  if (!panel) return;
  const x = document.getElementById('ccX');
  if (x) x.onclick = () => { CALLS.closed = true; callsHide(); callsCacheDrop(); };
  const tgl = document.getElementById('ccTgl');
  if (tgl){
    const collapsed = localStorage.getItem('pii.calls.collapsed') === '1';
    panel.classList.toggle('collapsed', collapsed);
    tgl.onclick = () => {
      const v = !panel.classList.contains('collapsed');
      panel.classList.toggle('collapsed', v);
      localStorage.setItem('pii.calls.collapsed', v ? '1' : '0');
    };
  }
})();

/* ---------- 启动 ---------- */
async function loadStats(){
  const el = document.getElementById('stats');
  try{
    const s = await api('/api/stats');
    const per = Object.entries(s.per_kind||{}).map(([k,v])=>`${kindLabel(k)||k} ${fmt(v)}`).join(' · ');
    if (s.restricted){
      const n = (s.allow||[]).length;
      el.innerHTML = t('stats.restricted') +
        `<br><span style="font-size:11px">${t('stats.restrictedTotal', {n})}</span>`;
    } else {
      // 段同步状态：导入封完一段后这里自己变成「已同步」，不用重启、也不用刷新页面
      const rl = s.reload;
      let sync = '';
      if (rl && rl.on){
        sync = rl.error
          ? ` · <b style="color:#ff8b6b" title="${esc(rl.error)}">${t('stats.partFail')}</b>`
          : rl.pending
            ? ` · <b style="color:#ffcf6b">${t('stats.loadingPart')}</b>`
            : ` <b style="color:#63d29a" title="${t('stats.syncedTitle')}">${t('stats.synced', {n: rl.parts})}</b>`;
      }
      let uniq = '';
      if (s.unique_idcard != null || s.unique_phone != null){
        uniq = `${t('stats.uniqueIdcard')} ${fmt(s.unique_idcard)} · ${t('stats.uniquePhone')} ${fmt(s.unique_phone)}`;
        if (s.unique_pending) uniq += ` <b style="color:#ffcf6b">${t('stats.uniqueUpdating')}</b>`;
      } else if (s.unique_pending){
        uniq = `<b style="color:#ffcf6b">${t('stats.uniqueComputing')}</b>`;
      }
      const sub = [uniq, per].filter(Boolean).join(' · ');
      el.innerHTML = `${t('stats.records')} ${fmt(s.records)} · ${t('stats.nodes')} ${fmt(s.nodes)} · ${t('stats.edges')} ${fmt(s.edges)}`
        + `<br><span style="font-size:11px">${sub}${sync}</span>`;
    }
  }catch(e){ el.textContent = t('stats.loadFail'); }
}

/* ⓘ 库概况：悬停展开，点击钉住（方便复制数字），Esc 或点空白关闭 */
function openInfo(open, pin){
  const pop = document.getElementById('iPop');
  const btn = document.getElementById('iBtn');
  if (!pop || !btn) return;
  if (pin === false) state.infoPinned = false;
  if (pin === true) state.infoPinned = true;
  const show = open || state.infoPinned;
  pop.hidden = !show;
  btn.classList.toggle('on', !!state.infoPinned);
}
// 触屏没有悬停：不绑 mouseenter/leave，统一走点击开合，避免点一下后弹层粘住
if (!COARSE){
  document.getElementById('iwrap').addEventListener('mouseenter', () => openInfo(true));
  document.getElementById('iwrap').addEventListener('mouseleave', () => openInfo(false));
}
document.getElementById('iBtn').addEventListener('click', ev => {
  ev.stopPropagation();
  openInfo(!state.infoPinned, !state.infoPinned);
});
document.getElementById('iX').addEventListener('click', ev => {
  ev.stopPropagation();
  openInfo(false, false);
});
document.addEventListener('click', ev => {
  if (!document.getElementById('iwrap').contains(ev.target)) openInfo(false, false);
});

/* 顶栏“设置”下拉：点齿轮开合，点菜单项 / 空白处 / Esc 关闭。
   类型 块在菜单里（保留原 id 与弹层，事件绑定不受影响），面板从菜单向左飞出；
   筛选已固定在查询输入框前面，不再搬进菜单；库概况、语言在顶栏。 */
(() => {
  const wrap = document.getElementById('navWrap');
  const btn = document.getElementById('navBtn');
  const pop = document.getElementById('navPop');
  if (!wrap || !btn || !pop) return;
  const subs = document.getElementById('navSubs');
  if (subs){
    const kbtn = document.getElementById('kindsBtn');
    if (kbtn) subs.appendChild(kbtn.closest('.kwrap'));
  }
  const hideSubs = () => {
    [['kindsPop','kindsBtn']].forEach(([p, b]) => {
      const pe = document.getElementById(p), be = document.getElementById(b);
      if (pe) pe.hidden = true;
      if (be) be.classList.remove('on');
    });
  };
  const open = (show) => {
    pop.hidden = !show; btn.classList.toggle('on', !!show);
    if (!show) hideSubs();
  };
  btn.addEventListener('click', ev => { ev.stopPropagation(); open(pop.hidden); });
  pop.addEventListener('click', ev => { if (ev.target.closest('.navitem')) open(false); });
  document.addEventListener('click', ev => { if (!wrap.contains(ev.target)) open(false); });
  document.addEventListener('keydown', ev => { if (ev.key === 'Escape') open(false); });
})();

let APP_STARTED = false;
async function startApp(){
  bindScan();
  if (APP_STARTED) return;
  APP_STARTED = true;

  loadViewPrefs();
  applyPanels();
  // 最近来电卡片：刷新页面时先把上次的卡片从本地缓存画出来（标"缓存"），
  // 不立刻跑一次读库 + 10 次图查询；稍后再拉一次真数据覆盖掉缓存态。
  callsHiddenLoad();
  const _cc = callsCacheLoad();
  if (_cc && _cc.length){
    CALLS.last = _cc;
    callsRender(callsVisible(_cc), true);
    const _top = _cc[0];
    CALLS.got = true;                     // 已有列表：不算"首次拿到"，避免误判成新来电
    CALLS.seen = _top ? `${_top.query}@${_top.at}` : '';
    CALLS.sig = JSON.stringify(_cc.map(c => [c.phone, c.at, c.name, c.age, c.address, c.others, c.matched, c.current]));
  }
  setTimeout(pollCalls, _cc && _cc.length ? 1200 : 0);
  applyI18n();          // 按已保存的语言刷一遍静态文案（此时 ME 已就绪，用户框也会被翻译）
  renderKinds();
  document.getElementById('kindsBtn').onclick = (ev)=>{ ev.stopPropagation(); openKinds(); };
  document.getElementById('kindsX').onclick = ()=> openKinds(false);
  loadFilterPrefs();
  renderFilter();
  // 悬停展开只在有鼠标的设备上启用；触屏统一点按钮开合，避免粘滞
  const fWrap = document.getElementById('filterWrap');
  if (fWrap && !COARSE){
    fWrap.addEventListener('mouseenter', filterHoverIn);
    fWrap.addEventListener('mouseleave', filterHoverOut);
  }
  document.getElementById('filterBtn').onclick = (ev)=>{
    ev.stopPropagation();
    clearTimeout(_filterHideT);
    openFilter(!state.filterPinned, !state.filterPinned);
  };
  document.getElementById('filterX').onclick = ()=>{ clearTimeout(_filterHideT); openFilter(false, false); };
  document.querySelectorAll('#sexChips button').forEach(b=>{ b.onclick = ()=> setFilterSex(b.dataset.sex); });
  document.getElementById('ageOn').onchange = (e)=> setFilterAgeOn(e.target.checked);
  document.getElementById('minAge').onchange = (e)=> setFilterMinAge(e.target.value);
  document.getElementById('maxAge').onchange = (e)=> setFilterMaxAge(e.target.value);
  const regInput = document.getElementById('regFilter');
  if (regInput){
    let regT = 0;
    const applyReg = ()=>{ clearTimeout(regT); regT = 0; setFilterRegion(regInput.value); };
    regInput.addEventListener('input', ()=>{ clearTimeout(regT); regT = setTimeout(applyReg, 260); });
    regInput.addEventListener('change', applyReg);
    regInput.addEventListener('keydown', e=>{ if (e.key === 'Enter'){ e.preventDefault(); applyReg(); } });
  }
  document.getElementById('filterReset').onclick = ()=> resetFilter();
  renderLegend();
  renderUserbox();
  resize();
  updateSearchMode();
  if (ME.role !== 'admin'){
    document.getElementById('hint').innerHTML = t('admin.hintRestricted');
  }

  document.getElementById('go').onclick = ()=> doSearch(document.getElementById('q').value);
  const qBox = document.getElementById('q');
  qBox.addEventListener('keydown', e=>{
    if (e.key === 'Enter') doSearch(e.target.value);
  });
  document.getElementById('fit').onclick = fitViewAll;
  document.getElementById('mode3d').onclick = ()=> setMode3D(state.mode !== '3d');
  document.getElementById('tglLeft').onclick = ()=> togglePanel('left');
  document.getElementById('tglRight').onclick = ()=> togglePanel('right');
  addEventListener('keydown', ev=>{
    const typing = /^(INPUT|TEXTAREA|SELECT)$/.test((ev.target.tagName||''));
    if (typing) return;
    if (ev.key === '['){ togglePanel('left'); }
    if (ev.key === ']'){ togglePanel('right'); }
    if (ev.key === 'f' || ev.key === 'F'){ ev.preventDefault(); clearTimeout(_filterHideT); openFilter(!state.filterPinned, !state.filterPinned); }
  });

  const p = new URLSearchParams(location.search);
  // ?panels=left,right / ?panels=1 直接带着面板打开（方便分享带上下文的链接）
  const pv = (p.get('panels') || '').trim();
  if (pv){
    if (pv === '1' || pv === 'both' || pv === 'all'){ panels.left = true; panels.right = true; }
    else {
      const want = pv.split(',').map(x=>x.trim());
      panels.left = want.includes('left');
      panels.right = want.includes('right');
    }
    applyPanels();
  }
  if (p.get('q')){
    document.getElementById('q').value = p.get('q');
    await doSearch(p.get('q'));
    // 分享用：?expand=phone,address 自动展开首层里指定类型的第一个节点
    const want = (p.get('expand')||'').split(',').map(x=>x.trim()).filter(Boolean);
    for (const kind of want){
      const kid = [...state.nodes.values()].find(n => n.level === 1 && n.kind === kind && !n.expanded);
      if (kid) { await expand(kid.id); await new Promise(r => setTimeout(r, 350)); }
    }
  }
  // 页面加载完默认聚焦查询输入框：等一帧布局稳定后再聚焦，且不触发页面滚动
  requestAnimationFrame(()=>{
    const box = document.getElementById('q');
    if (!box) return;
    try{ box.focus({preventScroll:true}); }catch(e){ box.focus(); }
  });
}

/* ===== 扫码 / 识字取号 =====
   两条识别通道，最终都归一到 11 位手机号：
   1) 二维码 / 条形码：原生 BarcodeDetector 优先，jsQR 兜底（仅 QR）；
   2) 纸面 / 屏幕上的印刷数字：Tesseract.js（本地 vendor，首次切到「识字」或
      拍照识别不到码时才加载，不进首屏）。
   摄像头拿不到时，两条路都还能用「拍照 / 相册」对静态图识别。
   隐私：号码只在内存里用于填框与查询，不写 localStorage、不打日志。 */
const SCAN = {
  open:false, mode:'code', stream:null, timer:0,
  det:undefined, cv:null, buf:null,
  jsqrLoading:null, ocrLoading:null, ocrWorker:null, ocrBusy:false,
  said:''
};

/* 全角数字 → 半角；再从任意文本里挑出第一个手机号（支持 tel:+86 前缀、带分隔符） */
function scanMobileOf(text){
  if (!text) return '';
  const s = String(text).replace(/[＀-￯]/g, ch => {
    const code = ch.charCodeAt(0);
    return code >= 0xFF10 && code <= 0xFF19 ? String.fromCharCode(code - 0xFEE0) : ch;
  });
  const ok = d => /^1[3-9]\d{9}$/.test(d) ? d : '';
  const pick = arr => {
    for (const tk of arr){
      if (tk.length === 11){ const h = ok(tk); if (h) return h; }
      if (tk.length === 13 && tk.slice(0,2) === '86'){ const h = ok(tk.slice(2)); if (h) return h; }
    }
    return '';
  };
  // 第一遍：按分隔符切出来的整块数字（tel:+8613800001234 / vCard 里的一堆 TEL）
  const a = pick(s.match(/\d+/g) || []);
  if (a) return a;
  // 第二遍：号码被空格、短横、括号拆开（138 0000 1234）。只合并这些"软分隔"，
  // 保留 / ; : , 当硬边界——否则 18 位身份证和号码会被粘成一条长数字，反而抽出假号码。
  // 注意：整块长度必须正好 11（或 13 带 86），不在长数字里滑窗硬切，避免误报。
  return pick(s.replace(/[\s \-()（）]/g, '').match(/\d+/g) || []);
}

/* OCR 文本专用：普通抽取失败后，把常见的形近误识归一（O/Q→0、I/l/|/!→1、
   S→5、B→8、Z→2、g→9），并去掉数字之间的 . _ 分隔（138.0000.1234）。
   仍然要求整块恰好 11 位，避免把大段英文/编号误判成手机号。 */
function scanMobileOfOcr(raw){
  if (!raw) return '';
  const direct = scanMobileOf(raw);
  if (direct) return direct;
  const fixed = String(raw)
    .replace(/[OoQq]/g, '0')
    .replace(/[Il|!]/g, '1')
    .replace(/[Ss]/g, '5')
    .replace(/[B]/g, '8')
    .replace(/[Zz]/g, '2')
    .replace(/[gG]/g, '9')
    .replace(/(\d)[._](?=\d)/g, '$1');
  return scanMobileOf(fixed);
}

/* 打码展示：138****1234 */
function scanMaskNum(n){
  n = String(n || ''); return n.length === 11 ? n.slice(0,3) + '****' + n.slice(7) : n;
}

function scanSay(msg, warn){
  const el = document.getElementById('scanMsg');
  if (!el) return;
  el.textContent = msg || '';
  el.classList.toggle('warn', !!warn);
  SCAN.said = msg || '';
}

function scanLoadScript(src){
  return new Promise((resolve, reject) => {
    const s = document.createElement('script');
    s.src = src; s.async = true;
    s.onload = () => resolve(true);
    s.onerror = () => reject(new Error('load script failed: ' + src));
    document.head.appendChild(s);
  });
}

/* 二维码解码器懒加载：只有真的点扫码才去取 vendor/jsqr.min.js */
function scanEnsureDecoder(){
  if (window.jsQR) return Promise.resolve(true);
  if (SCAN.jsqrLoading) return SCAN.jsqrLoading;
  SCAN.jsqrLoading = scanLoadScript('./vendor/jsqr.min.js')
    .then(() => !!window.jsQR).catch(() => false);
  return SCAN.jsqrLoading;
}

function scanDetector(){
  if (SCAN.det !== undefined) return SCAN.det;
  SCAN.det = null;
  try{
    // 不传 formats = 用它自己支持的码制全集；传了但某个码制不支持会抛错，没必要冒这风险
    if ('BarcodeDetector' in window) SCAN.det = new window.BarcodeDetector();
  }catch(e){ SCAN.det = null; }
  return SCAN.det;
}

/* 从一块 canvas 里解出条码文本：先原生，再 jsQR */
async function scanDecodeCanvas(cv){
  const det = scanDetector();
  if (det){
    try{
      const r = await det.detect(cv);
      if (r && r.length) return r.map(x => x.rawValue || '').filter(Boolean).join('\n');
    }catch(e){ /* 原生失败就往下走 */ }
  }
  let ctx = SCAN.buf;
  if (!ctx) ctx = SCAN.buf = document.createElement('canvas').getContext('2d', { willReadFrequently:true });
  const c2 = ctx.canvas;
  if (c2.width !== cv.width || c2.height !== cv.height){ c2.width = cv.width; c2.height = cv.height; }
  ctx.drawImage(cv, 0, 0);
  const img = ctx.getImageData(0, 0, c2.width, c2.height);
  if (await scanEnsureDecoder()){
    const r = window.jsQR(img.data, img.width, img.height, { inversionAttempts:'attemptBoth' });
    if (r && r.data) return r.data;
  }
  return '';
}

/* OCR 引擎懒加载：Tesseract worker + WASM 内核 + 英文数字模型，全部同源 vendor。
   只识别数字，用稀疏文本排版（PSM 11），模型用 best_int 量化版（约 2.8 MB）。 */
async function scanOcrWorker(){
  if (SCAN.ocrWorker) return SCAN.ocrWorker;
  if (SCAN.ocrLoading) return SCAN.ocrLoading;
  SCAN.ocrLoading = (async () => {
    const base = new URL('vendor/', document.baseURI).href;
    if (!window.Tesseract){
      await scanLoadScript(base + 'tesseract/tesseract.min.js');
    }
    if (!window.Tesseract) throw new Error('tesseract unavailable');
    const worker = await window.Tesseract.createWorker('eng', 1, {
      workerPath: base + 'tesseract/worker.min.js',
      corePath: base + 'tesseract/',          // worker 按 SIMD/LSTM 自动挑里面的 .wasm.js
      langPath: base + 'tessdata',
      gzip: true
    });
    try{
      const PSM = window.Tesseract.PSM || {};
      await worker.setParameters({
        tessedit_pageseg_mode: PSM.SPARSE_TEXT || '11',
        preserve_interword_spaces: '1',
        user_defined_dpi: '300'
      });
    }catch(e){ /* 参数设置失败不影响默认识别 */ }
    SCAN.ocrWorker = worker;
    return worker;
  })();
  try{
    return await SCAN.ocrLoading;
  }catch(e){
    SCAN.ocrLoading = null;
    throw e;
  }
}

async function scanOcrCanvas(cv){
  const worker = await scanOcrWorker();
  const { data } = await worker.recognize(cv);
  return (data && data.text) || '';
}

/* 关闭浮层时释放 WASM worker（移动端可占上百 MB）；模型文件已被强缓存，下次秒载 */
async function scanOcrTerminate(){
  const w = SCAN.ocrWorker;
  SCAN.ocrWorker = null;
  SCAN.ocrLoading = null;
  SCAN.ocrBusy = false;
  if (w){ try{ await w.terminate(); }catch(e){} }
}

/* 拿到一段文本：能抽出手机号就收工（填框 + 查询），抽不到返回 false 由调用方提示 */
function scanHit(text, fromOcr){
  const num = fromOcr ? scanMobileOfOcr(text) : scanMobileOf(text);
  if (!num) return false;
  scanClose();
  const q = document.getElementById('q');
  if (q){
    q.value = num;
    q.dispatchEvent(new Event('input', { bubbles:true }));
  }
  flash(t('scan.found', { n: scanMaskNum(num) }));
  try{ doSearch(num); }catch(e){}
  return true;
}

/* 从视频当前帧画一块指定长边的 canvas；没画面返回 null */
function scanVideoFrame(max, highRes){
  const v = document.getElementById('scanVid');
  if (!v || v.readyState < 2 || !v.videoWidth) return null;
  const cv = highRes ? (SCAN.ocrCv || (SCAN.ocrCv = document.createElement('canvas')))
                     : (SCAN.cv || (SCAN.cv = document.createElement('canvas')));
  const k = Math.min(1, max / Math.max(v.videoWidth, v.videoHeight));
  cv.width = Math.max(1, Math.round(v.videoWidth * k));
  cv.height = Math.max(1, Math.round(v.videoHeight * k));
  cv.getContext('2d', { willReadFrequently:true }).drawImage(v, 0, 0, cv.width, cv.height);
  return cv;
}

/* 扫码取景循环：约 6 帧/秒，480px 内解码 */
function scanCodeTick(){
  if (!SCAN.open || SCAN.mode !== 'code') return;
  try{
    const cv = scanVideoFrame(480, false);
    if (cv){
      scanDecodeCanvas(cv)
        .then(txt => {
          if (txt && SCAN.open && SCAN.mode === 'code' && !scanHit(txt, false)){
            if (SCAN.said !== t('scan.noNumber')) scanSay(t('scan.noNumber'), true);
          }
        })
        .catch(() => {});
    }
  }catch(e){}
  if (SCAN.open && SCAN.mode === 'code') SCAN.timer = setTimeout(scanCodeTick, 160);
}

/* 识字循环：OCR 较慢，串行执行、帧间隔放大，避免占满 CPU */
async function scanTextTick(){
  if (!SCAN.open || SCAN.mode !== 'text') return;
  if (!SCAN.ocrBusy){
    const cv = scanVideoFrame(1280, true);
    if (cv){
      SCAN.ocrBusy = true;
      scanSay(SCAN.ocrWorker ? t('scan.ocrBusy') : t('scan.ocrLoading'), false);
      try{
        const text = await scanOcrCanvas(cv);
        if (SCAN.open && SCAN.mode === 'text'){
          if (!scanHit(text, true)) scanSay(t('scan.textNoNumber'), true);
        }
      }catch(e){
        if (SCAN.open && SCAN.mode === 'text') scanSay(t('scan.ocrFail'), true);
      }finally{
        SCAN.ocrBusy = false;
      }
    }
  }
  if (SCAN.open && SCAN.mode === 'text') SCAN.timer = setTimeout(scanTextTick, 900);
}

function scanKickLoop(){
  if (SCAN.timer){ clearTimeout(SCAN.timer); SCAN.timer = 0; }
  if (!SCAN.open) return;
  if (SCAN.mode === 'text') scanTextTick(); else scanCodeTick();
}

function scanSetMode(mode){
  if (mode !== 'code' && mode !== 'text') return;
  SCAN.mode = mode;
  const mask = document.getElementById('scanMask');
  if (mask) mask.dataset.mode = mode;
  document.querySelectorAll('.scan-modes button').forEach(b => {
    b.classList.toggle('on', b.dataset.mode === mode);
  });
  if (mode === 'text'){
    scanSay(t('scan.textHint'), false);
    scanOcrWorker().catch(() => {});   // 预热；失败会在识别时给出提示
  }else{
    scanSay(t('scan.hint'), false);
    scanEnsureDecoder();
  }
  scanKickLoop();
}

async function scanOpen(){
  const mask = document.getElementById('scanMask');
  if (!mask || SCAN.open) return;
  SCAN.open = true;
  SCAN.said = '';
  mask.hidden = false;
  scanSetMode(SCAN.mode || 'code');

  if (!window.isSecureContext){
    scanSay(t('scan.insecure'), true);
    return;
  }
  if (!(navigator.mediaDevices && navigator.mediaDevices.getUserMedia)){
    scanSay(t('scan.noCam'), true);
    return;
  }
  await scanCamera();
}

/* 开摄像头；切回前台时也走这里 */
async function scanCamera(){
  if (!SCAN.open || SCAN.stream) return;
  try{
    SCAN.stream = await navigator.mediaDevices.getUserMedia({
      audio:false,
      video:{ facingMode:{ ideal:'environment' }, width:{ ideal:1280 }, height:{ ideal:1280 } }
    });
    if (!SCAN.open){                                  // 等待授权时用户已经关掉了
      SCAN.stream.getTracks().forEach(x => x.stop());
      SCAN.stream = null;
      return;
    }
    const v = document.getElementById('scanVid');
    v.srcObject = SCAN.stream;
    await v.play().catch(() => {});
    scanKickLoop();
  }catch(e){
    // 没有摄像头不影响「拍照 / 相册」与 OCR，停在当前模式的提示上即可
    if (SCAN.mode === 'text') scanSay(t('scan.noCam'), true);
    else scanSay(t('scan.noCam'), true);
  }
}

function scanStop(){
  if (SCAN.timer){ clearTimeout(SCAN.timer); SCAN.timer = 0; }
  const v = document.getElementById('scanVid');
  if (v){
    try{ v.pause(); }catch(e){}
    try{ v.srcObject = null; }catch(e){}
  }
  if (SCAN.stream){
    try{ SCAN.stream.getTracks().forEach(x => x.stop()); }catch(e){}
    SCAN.stream = null;
  }
}

function scanClose(){
  SCAN.open = false;
  scanStop();
  scanOcrTerminate();
  const mask = document.getElementById('scanMask');
  if (mask) mask.hidden = true;
}

/* 拍照 / 相册：先解条码，没有手机号再走 OCR（一张图两条路都试） */
async function scanFilePicked(file){
  if (!file) return;
  scanSay(t('scan.decoding'), false);
  let cv = null;
  try{
    const url = URL.createObjectURL(file);
    const img = new Image();
    await new Promise((res, rej) => { img.onload = res; img.onerror = rej; img.src = url; });
    cv = document.createElement('canvas');
    const max = 1600;   // OCR 需要更多像素，上限比实时帧高
    const k = Math.min(1, max / Math.max(img.naturalWidth || 1, img.naturalHeight || 1));
    cv.width = Math.max(1, Math.round((img.naturalWidth || 1) * k));
    cv.height = Math.max(1, Math.round((img.naturalHeight || 1) * k));
    cv.getContext('2d', { willReadFrequently:true }).drawImage(img, 0, 0, cv.width, cv.height);
    URL.revokeObjectURL(url);
  }catch(e){
    scanSay(t('scan.fail'), true);
    return;
  }
  try{
    // 按当前模式决定先跑哪条通道；只有首选通道"什么都没读出来"时才跨通道兜底，
    // 避免扫到不含手机号的二维码时还白白下载/运行 7MB 的 OCR 引擎。
    const textFirst = SCAN.mode === 'text';
    let codeText = '', ocrText = '', ocrError = false;

    const decodeCode = async () => {
      try{ codeText = await scanDecodeCanvas(cv); }catch(e){ codeText = ''; }
      return scanHit(codeText, false);
    };
    const decodeOcr = async () => {
      scanSay(SCAN.ocrWorker ? t('scan.ocrBusy') : t('scan.ocrLoading'), false);
      try{ ocrText = await scanOcrCanvas(cv); }
      catch(e){ ocrError = true; return false; }
      return scanHit(ocrText, true);
    };

    if (textFirst){
      if (await decodeOcr()) return;
      if (ocrError){ scanSay(t('scan.ocrFail'), true); return; }
      if ((ocrText || '').trim()){ scanSay(t('scan.textNoNumber'), true); return; }
      if (await decodeCode()) return;
      scanSay(t('scan.fail'), true);
    }else{
      if (await decodeCode()) return;
      if ((codeText || '').trim()){ scanSay(t('scan.noNumber'), true); return; }
      if (await decodeOcr()) return;
      if (ocrError){ scanSay(t('scan.ocrFail'), true); return; }
      scanSay((ocrText || '').trim() ? t('scan.textNoNumber') : t('scan.fail'), true);
    }
  }catch(e){
    scanSay(t('scan.fail'), true);
  }
}

function bindScan(){
  const btn = document.getElementById('scanBtn');
  const mask = document.getElementById('scanMask');
  if (!btn || !mask) return;
  btn.addEventListener('click', e => { e.preventDefault(); scanOpen(); });
  const x = document.getElementById('scanX');
  if (x) x.addEventListener('click', scanClose);
  mask.addEventListener('click', e => { if (e.target === mask) scanClose(); });
  document.querySelectorAll('.scan-modes button').forEach(b => {
    b.addEventListener('click', () => scanSetMode(b.dataset.mode));
  });
  const pick = document.getElementById('scanPick');
  const file = document.getElementById('scanFile');
  if (pick && file) pick.addEventListener('click', () => file.click());
  if (file) file.addEventListener('change', () => {
    const f = file.files && file.files[0];
    file.value = '';
    if (f) scanFilePicked(f);
  });
  // 切到后台就把摄像头关掉，别白耗电；切回来还开着就重开
  document.addEventListener('visibilitychange', () => {
    if (document.hidden){ if (SCAN.open) scanStop(); }
    else if (SCAN.open && !SCAN.stream) scanCamera();
  });
  document.addEventListener('keydown', e => { if (e.key === 'Escape' && !mask.hidden) scanClose(); });
}

(async () => {
  // 语言在登录前就生效：登录页（遮罩）也能中英切换
  loadLang();
  const _lb = document.getElementById('langBtn');
  if (_lb) _lb.onclick = cycleLang;
  const _ll = document.getElementById('lgLang');
  if (_ll) _ll.onclick = cycleLang;
  applyI18n();
  try{
    const r = await fetch('/api/me');
    if (!r.ok) throw new Error(t('err.notSignedIn'));
    ME = await r.json();
  }catch(e){
    showLogin();
    return;
  }
  startApp();
})();
