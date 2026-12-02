<script setup lang="ts">
// 人体经络图谱：14 条经的循行线 + 穴位点，点穴入方、点经看详情。
//
// ## 数据从哪来
//
// 全部来自 `src/case/data.ts`（由原向导的常量块机械生成）：`MER[].paths` 是 SVG 路径，
// `MER[].pts` 是 `[穴名, 代码, x, y, view, 特定穴]`，坐标画在 320×620 的正面/背面人体轮廓里。
// 因此这个组件**不含任何医学数据**，只管画与点。
//
// ## 三件事各自的口径
//
// - **视图切换**：`view='F'|'B'`，靠 `[data-view]` 隐藏另一半元素的 `.vF/.vB` 类；
// - **选中**：未选中的经脉只留 16% 透明度（避免 14 条线糊成一团），选中即 100% + 流动虚线；
// - **镜像**：非正中经（任督之外）左右对称画两遍 —— 图是俯视人体，左右经同名同穴，
//   分开画会让「点左侧合谷」无从表达（临床上也就等价）。
import { computed, ref } from 'vue'
import { ALL_M, MER, REGIONS, SIX_COLOR, SIX_NAME, mColor, mShort, type MeridianInfo } from '../../case/data.ts'

const props = defineProps<{
  selected: string
  view: string
  /** 已在处方里的穴名 —— 画外圈高亮，避免重复入方 */
  rxPoints?: string[]
}>()

const emit = defineEmits<{
  (e: 'update:selected', v: string): void
  (e: 'update:view', v: string): void
  (e: 'add-point', name: string): void
}>()

/** 人体轮廓（含左右镜像）—— 与坐标同一套 viewBox，改这里必须同步改 `MER[].paths` */
const SIL: { tag: string; d?: string; cx?: number; cy?: number; rx?: number; ry?: number }[] = [
  { tag: 'ellipse', cx: 160, cy: 50, rx: 24, ry: 28 },
  { tag: 'path', d: 'M148,76 L172,76 L174,102 L146,102 Z' },
  {
    tag: 'path',
    d: 'M146,100 C120,104 106,112 104,124 C100,160 108,210 116,252 C120,274 118,290 114,302 L206,302 C202,290 200,274 204,252 C212,210 220,160 216,124 C214,112 200,104 174,100 Z',
  },
  {
    tag: 'path',
    d: 'M216,124 C226,132 232,150 236,172 C240,196 246,224 250,248 C253,266 256,286 258,304 C259,312 262,318 260,322 C256,328 248,326 246,320 C243,306 240,288 236,270 C232,248 226,222 222,200 C218,178 212,152 204,136 Z',
  },
  {
    tag: 'path',
    d: 'M160,302 L206,302 C208,336 204,376 200,420 C198,452 196,488 196,520 C196,544 197,562 199,578 C201,588 203,594 200,598 C194,602 186,600 184,594 C182,578 181,560 180,540 C178,508 176,472 174,436 C172,404 168,368 164,336 Z',
  },
]

const cur = computed(() => ALL_M.find((m) => m.id === props.selected))
const curColor = computed(() => mColor(props.selected))

const orientation = computed(() =>
  props.view === 'F'
    ? '前面观 · 手三阴从胸走手 · 足三阴从足走腹胸 · 阳明行身之前'
    : '背面观 · 手三阳从手走头 · 足三阳从头走足 · 太阳行身之后'
)

const rxSet = computed(() => new Set(props.rxPoints ?? []))
const inRx = (name: string) => rxSet.value.has(name)

/* ---------------------------------------------------------------- 缩放
 *
 * 改 `width` 而不是 CSS transform：transform 只做视觉缩放，布局盒不变，
 * 滚动条不会跟着长出来，放大后右边一半根本滚不到。`.map` 本身 overflow:auto，
 * 宽度变大后横向/纵向滚动自然可用。
 * 上限 2.5：再大穴位标签也开始发虚，且 376px 的栏里横向滚起来没完。
 */
const zoom = ref(1)
const ZOOM_MIN = 1
const ZOOM_MAX = 2.5
const ZOOM_STEP = 0.25

/** 步进取整：避免 1 + 0.2 这类浮点尾巴把百分比显示成 120.00000000000001% */
function clampZoom(z: number) {
  zoom.value = Math.min(ZOOM_MAX, Math.max(ZOOM_MIN, Math.round(z / ZOOM_STEP) * ZOOM_STEP))
}
function zoomIn() {
  clampZoom(zoom.value + ZOOM_STEP)
}
function zoomOut() {
  clampZoom(zoom.value - ZOOM_STEP)
}
function resetZoom() {
  clampZoom(1)
}

/** ⌘/Ctrl + 滚轮缩放（触控板捏合也会带修饰键）；普通滚轮仍交给列表滚动，绝不拦 */
function onWheel(e: WheelEvent) {
  if (!(e.ctrlKey || e.metaKey)) return
  e.preventDefault()
  clampZoom(zoom.value + (e.deltaY < 0 ? ZOOM_STEP : -ZOOM_STEP))
}

/** zoom>1 才给内联样式覆盖 `max-width:320px`；等于 1 时 undefined，吃回默认样式 */
const svgStyle = computed(() =>
  zoom.value > 1 ? { width: `${Math.round(320 * zoom.value)}px`, maxWidth: 'none' } : undefined,
)

/** 特定穴里可一键入方的（值本身是一个穴名，且能在穴位索引里查到） */
function singlePoint(v: string) {
  return !v.includes('·') && !v.includes('（') && /^[\u4e00-\u9fa5]{2,4}$/.test(v)
}

/** 该穴位是否属于经外（图例里「经外」分组用不到，但风险提示要区分） */
const hasPts = (m: MeridianInfo) => !!m.pts?.length
</script>

<template>
  <!-- tabindex 不是为了聚焦点按，而是让这一列可用键盘滚动：
       人形图本身就比可视区高，图例与详情卡在它下面，纯鼠标滚轮够用但键盘用户会卡住。 -->
  <div class="map" tabindex="0" aria-label="人体经络图谱" :class="{ 'has-sel': !!selected }">
    <div class="map-head">
      <div class="seg">
        <button type="button" :class="{ on: view === 'F' }" @click="emit('update:view', 'F')">正面</button>
        <button type="button" :class="{ on: view === 'B' }" @click="emit('update:view', 'B')">背面</button>
      </div>
      <span class="orient">{{ orientation }}</span>
      <div class="zoomctl" role="group" aria-label="图谱缩放">
        <button type="button" title="缩小" :disabled="zoom <= ZOOM_MIN" @click="zoomOut">−</button>
        <button
          type="button"
          class="zval"
          :title="zoom === 1 ? '当前 100%' : '点击还原 100%'"
          @click="resetZoom"
        >
          {{ Math.round(zoom * 100) }}%
        </button>
        <button type="button" title="放大（⌘/Ctrl + 滚轮也可）" :disabled="zoom >= ZOOM_MAX" @click="zoomIn">＋</button>
      </div>
    </div>

    <!-- 题引：只出现在图谱栏（与取穴操作呼应）与打印页脚（caseexport.ts），
         绝不进 caseMarkdown()/caseText() —— 与向导原版逐字一致是测试钉死的契约 -->
    <p class="epigraph">「经脉者，所以能决死生，处百病，调虚实，不可不通。」<span class="src">—— 《灵枢·经脉》</span></p>

    <svg
      :data-view="view"
      viewBox="0 0 320 620"
      role="img"
      aria-label="人体经络示意图"
      :style="svgStyle"
      @wheel="onWheel"
    >
      <component
        :is="s.tag === 'ellipse' ? 'ellipse' : 'path'"
        v-for="(s, i) in SIL"
        :key="'sil' + i"
        class="sil"
        :cx="s.cx"
        :cy="s.cy"
        :rx="s.rx"
        :ry="s.ry"
        :d="s.d"
      />
      <g transform="translate(320,0) scale(-1,1)">
        <path v-for="(s, i) in SIL.slice(3)" :key="'mir' + i" class="sil" :d="s.d" />
      </g>

      <!--
        分两层画：**先所有经的线，再所有经的穴**。
        一个经一个经地「线+穴」连着画，会让后画的经（DOM 在后 ⇒ 命中优先级更高）
        的透明热线盖住先画的经的穴位 —— 明明点的是穴，结果选中了别的经。
        穴位永远在最上层才符合「点穴入方 > 点经看详情」的预期。
      -->
      <g
        v-for="m in MER"
        :key="'L' + m.id"
        class="mgroup"
        :class="{ sel: selected === m.id }"
        :style="{ color: SIX_COLOR[m.six] }"
        @click="emit('update:selected', m.id)"
      >
        <title>{{ m.name }}（点击查看详情）</title>
        <path v-for="(p, i) in m.paths || []" :key="'p' + i" class="mpath" :class="'v' + p[0]" :d="p[1]" :stroke="SIX_COLOR[m.six]" />
        <!-- 透明热区：线只有 2.2px，直接点线几乎点不中 -->
        <path
          v-for="(p, i) in m.paths || []"
          :key="'hit' + i"
          class="mhit"
          :class="'v' + p[0]"
          :d="p[1]"
          @click.stop="emit('update:selected', m.id)"
        />
        <!-- 非正中经左右各画一遍 -->
        <g v-if="!m.mid" transform="translate(320,0) scale(-1,1)">
          <path v-for="(p, i) in m.paths || []" :key="'mp' + i" class="mpath" :class="'v' + p[0]" :d="p[1]" :stroke="SIX_COLOR[m.six]" />
          <path
            v-for="(p, i) in m.paths || []"
            :key="'mh' + i"
            class="mhit"
            :class="'v' + p[0]"
            :d="p[1]"
            @click.stop="emit('update:selected', m.id)"
          />
        </g>
      </g>

      <g
        v-for="m in MER"
        :key="'P' + m.id"
        class="mgroup"
        :class="{ sel: selected === m.id }"
        :style="{ color: SIX_COLOR[m.six] }"
      >
        <g v-for="p in m.pts || []" :key="'pt' + p[1]" :class="'v' + p[4]">
          <circle
            class="mpt"
            :class="{ rx: inRx(p[0]) }"
            :cx="p[2]"
            :cy="p[3]"
            r="3.4"
            :fill="SIX_COLOR[m.six]"
            @click.stop="emit('add-point', p[0])"
          >
            <title>{{ p[0] }} {{ p[1] }}{{ p[5] ? ' · ' + p[5] : '' }}（点击入方）</title>
          </circle>
          <circle
            class="mhit-pt"
            :class="'v' + p[4]"
            :cx="p[2]"
            :cy="p[3]"
            r="7"
            @click.stop="emit('add-point', p[0])"
          />
          <text class="mlabel" :class="'v' + p[4]" :x="p[2] + 5" :y="p[3] + 3">{{ p[0] }}</text>
        </g>
        <g v-if="!m.mid" transform="translate(320,0) scale(-1,1)">
          <g v-for="p in m.pts || []" :key="'mpt' + p[1]" :class="'v' + p[4]">
            <circle
              class="mpt"
              :class="{ rx: inRx(p[0]) }"
              :cx="p[2]"
              :cy="p[3]"
              r="3.4"
              :fill="SIX_COLOR[m.six]"
              @click.stop="emit('add-point', p[0])"
            >
              <title>{{ p[0] }} {{ p[1] }}（点击入方）</title>
            </circle>
            <circle
              class="mhit-pt"
              :class="'v' + p[4]"
              :cx="p[2]"
              :cy="p[3]"
              r="7"
              @click.stop="emit('add-point', p[0])"
            />
          </g>
        </g>
      </g>
    </svg>

    <div class="legend">
      <button
        v-for="m in MER"
        :key="'leg' + m.id"
        type="button"
        class="leg"
        :class="{ on: selected === m.id }"
        :style="selected === m.id ? { background: mColor(m.id), borderColor: mColor(m.id), color: '#fff' } : undefined"
        @click="emit('update:selected', m.id)"
      >
        <i class="dot" :style="{ background: mColor(m.id) }" />{{ m.short }}
      </button>
      <button
        v-for="m in ALL_M.filter((x) => !x.paths)"
        :key="'legx' + m.id"
        type="button"
        class="leg"
        :class="{ on: selected === m.id }"
        @click="emit('update:selected', m.id)"
      >
        <i class="dot" :style="{ background: mColor(m.id) }" />{{ m.short }}
      </button>
    </div>

    <!-- 选中经脉的详情：流注、循行、病候、特定穴、图谱穴 -->
    <div v-if="cur" class="info">
      <div class="info-head">
        <b :style="{ color: curColor }">{{ cur.name }}</b>
        <span class="badge" :style="{ background: curColor + '22', color: curColor, borderColor: curColor + '66' }">
          {{ SIX_NAME[cur.six] }}
        </span>
        <span v-if="cur.grp" class="badge">{{ cur.grp }}</span>
      </div>
      <div class="meta">
        <span v-if="cur.flow"><b>流注：</b>{{ cur.flow }}</span>
        <span v-if="cur.view"><b>图谱：</b>{{ cur.view === 'F' ? '前面观' : '背面观' }}</span>
      </div>
      <div v-if="cur.route" class="block">
        <h5>循行概要</h5>
        <p>{{ cur.route }}</p>
      </div>
      <div v-if="cur.sick" class="block">
        <h5>主要病候</h5>
        <p>{{ cur.sick }}</p>
      </div>
      <div v-if="cur.note" class="block">
        <h5>提要</h5>
        <p>{{ cur.note }}</p>
      </div>
      <div v-if="cur.sp" class="block">
        <h5>特定穴</h5>
        <div class="grid">
          <div v-for="(v, k) in cur.sp" :key="k" class="cell">
            <span><small>{{ k }}</small><b>{{ v }}</b></span>
            <button v-if="singlePoint(v)" type="button" class="add" title="加入处方" @click="emit('add-point', v)">＋</button>
          </div>
        </div>
      </div>
      <div v-if="hasPts(cur)" class="block">
        <h5>图谱腧穴 · 点击 ＋ 直接入方</h5>
        <div class="grid">
          <div v-for="p in cur.pts" :key="p[1]" class="cell">
            <span>
              <b>{{ p[0] }}</b>
              <small>{{ p[1] }}</small>
              <small v-if="p[5]">{{ p[5] }}</small>
            </span>
            <button type="button" class="add" title="加入处方" @click="emit('add-point', p[0])">＋</button>
          </div>
        </div>
      </div>
    </div>

    <details class="regions">
      <summary>按症状分区查归经（{{ REGIONS.length }} 个分区）</summary>
      <div class="grid2">
        <div v-for="r in REGIONS" :key="r[0]" class="region">
          <b>{{ r[0] }}</b>
          <div class="rchips">
            <button
              v-for="id in r[1]"
              :key="id"
              type="button"
              class="leg sm"
              :class="{ on: selected === id }"
              @click="emit('update:selected', id)"
            >
              <i class="dot" :style="{ background: mColor(id) }" />{{ mShort(id) }}
            </button>
          </div>
          <div class="rhint">{{ r[2] }}</div>
        </div>
      </div>
    </details>
  </div>
</template>

<style scoped>
.map {
  display: flex;
  flex-direction: column;
  gap: 10px;
  min-height: 0;
  height: 100%;
  overflow: auto;
  padding-right: 2px;
  outline: none;
}
.map:focus-visible {
  outline: 1px solid var(--accent);
  outline-offset: -1px;
}
.map-head {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
}
.seg {
  display: inline-flex;
  border: 1px solid var(--border);
  border-radius: 6px;
  overflow: hidden;
  flex: none;
}
.seg button {
  border: 0;
  background: var(--bg);
  color: var(--text-2);
  padding: 3px 12px;
  font-size: 12px;
  cursor: pointer;
}
.seg button.on {
  background: var(--accent);
  color: #fff;
}
.orient {
  font-size: 11px;
  color: var(--text-2);
  line-height: 1.5;
}
/* ---- 缩放控件：与正面/背面 .seg 同形 ---- */
.zoomctl {
  display: inline-flex;
  align-items: center;
  border: 1px solid var(--border);
  border-radius: 6px;
  overflow: hidden;
  flex: none;
  margin-left: auto;
}
.zoomctl button {
  border: 0;
  background: var(--bg);
  color: var(--text-2);
  padding: 3px 8px;
  font-size: 12px;
  line-height: 1.4;
  cursor: pointer;
  font-family: inherit;
}
.zoomctl button:hover:not(:disabled) {
  background: var(--bg-3);
  color: var(--text);
}
.zoomctl button:disabled {
  opacity: 0.4;
  cursor: default;
}
.zoomctl .zval {
  min-width: 46px;
  text-align: center;
  font-size: 11px;
  border-left: 1px solid var(--border);
  border-right: 1px solid var(--border);
}
/* ---- 题引（只住图谱栏，不进任何导出文本） ---- */
.epigraph {
  margin: -2px 0 0;
  text-align: center;
  font-size: 11px;
  color: var(--text-2);
  opacity: 0.85;
  line-height: 1.6;
  user-select: none;
}
.epigraph .src {
  display: block;
  font-size: 10px;
  opacity: 0.8;
  margin-top: 1px;
}
svg {
  width: 100%;
  max-width: 320px;
  margin: 0 auto;
  display: block;
  flex: none;
}
.sil {
  fill: var(--bg-3);
  stroke: var(--border);
  stroke-width: 1.2;
}
.mgroup {
  opacity: 0.5;
  transition: opacity 0.25s;
  cursor: pointer;
}
/* 有选中经脉时，其余压到很淡（14 条线不压会糊成一团）；没选中时保持整体可读 */
.map.has-sel .mgroup {
  opacity: 0.16;
}
.mgroup:hover {
  opacity: 0.6;
}
.mgroup.sel {
  opacity: 1;
}
.mpath {
  fill: none;
  stroke-width: 2.2;
  stroke-linecap: round;
  stroke-linejoin: round;
}
.mgroup.sel .mpath {
  stroke-width: 3;
  stroke-dasharray: 9 6;
  animation: flow 1.1s linear infinite;
  filter: drop-shadow(0 0 3px currentColor);
}
@keyframes flow {
  to {
    stroke-dashoffset: -15;
  }
}
svg[data-view='F'] .vB {
  display: none;
}
svg[data-view='B'] .vF {
  display: none;
}
.mpt {
  stroke: var(--bg);
  stroke-width: 1.2;
  cursor: pointer;
  transition: stroke-width 0.15s, r 0.15s;
}
.mpt:hover {
  stroke: #b4651f;
  stroke-width: 2;
}
/* 透明热区：fill 用近乎全透明而非 none —— `fill:none` 在多数实现里不参与命中测试 */
.mhit {
  fill: none;
  stroke: rgba(0, 0, 0, 0.01);
  stroke-width: 14;
  cursor: pointer;
}
.mhit-pt {
  fill: rgba(0, 0, 0, 0.01);
  stroke: none;
  cursor: pointer;
}
.mpt.rx {
  stroke: #b4651f;
  stroke-width: 2.2;
  r: 4.4;
}
.mlabel {
  font-size: 8.6px;
  fill: var(--text);
  paint-order: stroke;
  stroke: var(--bg);
  stroke-width: 2.6px;
  font-weight: 700;
  pointer-events: none;
  opacity: 0;
  transition: opacity 0.25s;
}
.mgroup.sel .mlabel {
  opacity: 1;
}
.legend {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
}
.leg {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 2px 8px;
  font-size: 11px;
  border-radius: 999px;
  border: 1px solid var(--border);
  background: var(--bg);
  color: var(--text-2);
  cursor: pointer;
}
.leg.sm {
  font-size: 10.5px;
  padding: 1px 6px;
}
.leg:hover {
  border-color: var(--accent);
  color: var(--text);
}
.leg .dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  flex: none;
}
.leg.on .dot {
  background: #fff !important;
}
.info {
  border: 1px solid var(--border);
  border-radius: 8px;
  padding: 10px 12px;
  background: var(--bg-2);
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.info-head {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  font-size: 14px;
}
.badge {
  font-size: 10.5px;
  padding: 1px 7px;
  border-radius: 999px;
  border: 1px solid var(--border);
  color: var(--text-2);
}
.meta {
  display: flex;
  flex-direction: column;
  gap: 2px;
  font-size: 11.5px;
  color: var(--text-2);
}
.block h5 {
  margin: 0 0 4px;
  font-size: 11.5px;
  color: var(--text-2);
  font-weight: 600;
}
.block p {
  margin: 0;
  font-size: 12px;
  line-height: 1.65;
  color: var(--text);
}
.grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(120px, 1fr));
  gap: 4px;
}
.cell {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 4px;
  border: 1px solid var(--border);
  border-radius: 5px;
  padding: 2px 4px 2px 7px;
  background: var(--bg);
  font-size: 11.5px;
}
.cell span {
  display: flex;
  align-items: baseline;
  gap: 4px;
  min-width: 0;
}
.cell small {
  font-size: 10px;
  color: var(--text-2);
}
.add {
  border: 1px solid var(--border);
  background: var(--bg-2);
  color: var(--text-2);
  border-radius: 4px;
  width: 18px;
  height: 18px;
  line-height: 1;
  cursor: pointer;
  flex: none;
  padding: 0;
}
.add:hover {
  background: var(--accent);
  border-color: var(--accent);
  color: #fff;
}
.regions summary {
  font-size: 11.5px;
  color: var(--text-2);
  cursor: pointer;
  padding: 2px 0;
}
.grid2 {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(150px, 1fr));
  gap: 6px;
  margin-top: 6px;
}
.region {
  border: 1px solid var(--border);
  border-radius: 6px;
  padding: 5px 7px;
  background: var(--bg);
}
.region b {
  font-size: 11.5px;
  display: block;
  margin-bottom: 3px;
}
.rchips {
  display: flex;
  flex-wrap: wrap;
  gap: 3px;
}
.rhint {
  font-size: 10px;
  color: var(--text-2);
  line-height: 1.5;
  margin-top: 3px;
  opacity: 0.85;
}
</style>
