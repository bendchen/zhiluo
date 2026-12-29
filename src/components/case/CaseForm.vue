<script setup lang="ts">
// 病例表单 · 七节（模板 docs/病例页面-复诊对照3.html）：
//   一 患者信息 → 二 经络诊察（ExamSection）→ 三 辨经（DiffSection）
//   → 四 选经 → 五 选穴配穴 → 六 施术方案 → 七 验效复察
//
// 所有字段直接读写父组件传入的 `doc`（对象身份不变）；脏标记与保存由 CaseStudio 负责。
// 这里只管录入与只读预览（`readonly`）：
//   - 只读（历史诊次）时全部输入框 disabled，chip 组件由 `:disabled` 关掉点击；
//   - 复诊沿用来的字段由 CaseStudio 在建第 N 诊时拷进本 `doc`，本组件只显示沿用条。
import { computed, ref } from 'vue'
import {
  DUI_LAYOUT,
  MER12_DOTS,
  MER12_IDS,
  MER12_LABELS,
  MER_DOTS,
  MER_IDS,
  MER_LABELS,
  OPT,
  POINT_METHODS,
  pmPlaceholder,
  pointMerOf,
  symptomCandidates,
  symptomPoolOf,
  type CasePrev,
} from '../../case/options.ts'
import { FREQ, MOXA, POSITIONS, mColor, mName } from '../../case/data.ts'
import type { CaseDoc } from '../../case/types.ts'
import { resolvePointName } from '../../case/point-search.ts'
import { NATIONAL_NAMES } from '../../case/national-points.ts'
import CasePhotos from './CasePhotos.vue'
import Chips from './Chips.vue'
import DiffSection from './DiffSection.vue'
import ExamSection from './ExamSection.vue'
import PointInput from './PointInput.vue'
import PrevFillBtn from './PrevFillBtn.vue'
import QuickPick from './QuickPick.vue'

const props = withDefaults(
  defineProps<{
    doc: CaseDoc
    /** 当前节（0..6），由 CaseStudio 目录条与滚动跟踪驱动 */
    step?: number
    guid: string | null
    /** 历史诊次只读预览 */
    readonly?: boolean
    /** 上诊参照（复诊沿用 / 只读历史时给出），用于「上诊阳性 / 辨经 / 处方 / 针后」 */
    prev?: CasePrev | null
    /** 上诊完整文书，供各字段「带入上诊内容」按钮按项拷贝 */
    prevDoc?: CaseDoc | null
    /** 本诊来源：new 初诊 / followup 复诊沿用 / edit 已存档诊次 / history 只读历史 */
    kind?: 'new' | 'followup' | 'edit' | 'history'
  }>(),
  { step: 0, readonly: false, prev: null, prevDoc: null, kind: 'new' },
)

const emit = defineEmits<{
  (e: 'step-change', i: number): void
  (e: 'notice', msg: string): void
  /** 姓名框失焦：让外壳检查同名（只在未建篇的新病例上有意义） */
  (e: 'name-blur'): void
  /** 附图上传完成（IPC 已落盘，但 case.json 还没写）：外壳据此标脏并自动保存 */
  (e: 'dirty'): void
  /** 上诊参照一键沿用：mer 同上诊经络 / mech 同上诊病机 / rx 带入上诊处方 / vas 针前接上诊针后 */
  (e: 'prev-action', kind: 'mer' | 'mech' | 'rx' | 'vas'): void
}>()

/* ---------------- 滚动定位 + 当前节 ---------------- */
const scroller = ref<HTMLElement | null>(null)

function scrollToStep(i: number) {
  const el = scroller.value?.querySelector(`#sec${i + 1}`) as HTMLElement | null
  el?.scrollIntoView({ behavior: 'smooth', block: 'start' })
}

function onScroll() {
  const box = scroller.value
  if (!box) return
  const top = box.getBoundingClientRect().top + 90
  let cur = 0
  for (let i = 1; i <= 7; i++) {
    const el = box.querySelector(`#sec${i}`) as HTMLElement | null
    if (el && el.getBoundingClientRect().top <= top) cur = i - 1
  }
  if (cur !== props.step) emit('step-change', cur)
}

/* ---------------- 沿用条（第一节顶部） ---------------- */
const reuseSrc = computed(() => {
  if (props.kind === 'history') return `第${props.doc.meta.visit}诊 · ${props.doc.meta.date}`
  if (props.kind === 'edit') return `第${props.doc.meta.visit}诊 · ${props.doc.meta.date}`
  if (props.kind === 'followup' && props.prev) return `资料来自第${props.prev.visit}诊（${props.prev.date}）`
  return '首次就诊'
})
const reuseDim = computed(() => {
  const m = props.doc.meta
  return [m.gender, m.age ? `${m.age}岁` : '', m.occupation].filter(Boolean).join(' · ') || '—'
})
const reuseHint = computed(() => {
  if (props.kind === 'history') {
    return `这是第${props.doc.meta.visit}诊的原始记录（只读），改不了；要看下一诊怎么带过来，点上方「以此诊为基础复诊」。`
  }
  if (props.kind === 'edit') {
    return '本诊已存档：修改只作用于本诊（保存后写回该篇），历史诊次原样保留。复诊请点左侧「⟲ 复诊调出」从该患者最新一诊建下一诊。'
  }
  if (props.kind === 'followup' && props.prev) {
    return '姓名 / 性别 / 年龄 / 职业 / 现病史与全身简况 / 既往史 / 用药过敏 / 月经婚育 / 禁忌筛查都从上一诊带过来了，改这里只作用于本诊，历史诊次原样保留。主诉带入后请按本诊改写；病机、异常经络、处方每诊重新察经辨出来，不自动沿用。'
  }
  return '初诊：姓名、性别、年龄、职业与病史需手工录入，禁忌筛查在本节末尾勾选。本次保存后，下次复诊这些字段自动带过来。'
})

/* ---------------- 四 · 选经 ---------------- */
function setSelMethod(v: string | string[]) {
  props.doc.sel.method = v as string
}
function setSelMain(v: string | string[]) {
  props.doc.sel.main = v as string
}
function setSelSide(v: string | string[]) {
  props.doc.sel.side = v as string
}

const selMers = computed(() => {
  const main = props.doc.sel.main
  const aux = (props.doc.sel.aux || []).filter(Boolean)
  return (main ? [main] : []).concat(aux)
})

const selHead = computed(() => {
  const s = props.doc.sel
  return {
    basis: s.basis.length ? s.basis.join('、') : '未勾选',
    method: s.method || '未选',
    detail: s.detail.length ? ` · 细则：${s.detail.join('、')}` : '',
    principle: s.principle || '—',
    goal: s.goal || '—',
    reason: [s.condition, s.why].filter(Boolean).join('；'),
  }
})

/** 选经汇总：逐条治疗经脉聚合 辨经来源 / 诊察支撑 / 处方入穴（只读） */
const selCards = computed(() => {
  const mers = selMers.value
  const hasDiff = !!props.doc.diff.primary
  const main = props.doc.sel.main
  return mers.map((m) => {
    const fis = props.doc.exam.findings.filter((f) => f.mer === m)
    const rxPts = props.doc.rx.points.filter((p) => pointMerOf(p.name) === m)
    const fromPri = props.doc.diff.primary === m
    const fromSec = props.doc.diff.secondary.includes(m)
    const fromBadge = fromPri ? '辨经主病经' : fromSec ? '辨经受累经' : hasDiff ? '新定治经' : ''
    return {
      m,
      name: mName(m),
      color: mColor(m),
      main: m === main,
      fromBadge,
      fromPri,
      n: fis.length,
      linked: fis.some((f) => f.linked),
                rxCount: rxPts.length,
                rxLabel: rxPts.map((p) => p.name + (p.method ? `（${p.method}）` : '')).join('、'),
      hasRx: props.doc.rx.points.length > 0,
    }
  })
})

const selGap = computed(() => {
  const mers = selMers.value
  const main = props.doc.sel.main
  if (!mers.length) {
    return props.doc.rx.points.length ? '处方已有穴位但尚未选经，请先回左列定主辅。' : ''
  }
  const parts: string[] = []
  if (!main) parts.push('尚未选定主经。')
  if (!props.doc.rx.points.length && main) parts.push('处方尚未选穴——治疗经脉定了，穴要跟上。')
  const notIn = props.doc.rx.points
    .filter((p) => {
      const om = pointMerOf(p.name)
      return !om || om === 'EX' || !mers.includes(om)
    })
    .map((p) => p.name)
  if (notIn.length) {
    parts.push(`处方中 ${notIn.length} 穴（${notIn.join('、')}）不属于治疗经脉——奇经穴/对穴/反应点属正常例外，其余请核对。`)
  }
  if (!parts.length) parts.push('选经与处方对应齐整。')
  return parts.join(' ')
})

/* ---------------- 五 · 选穴配穴 ---------------- */
const DUI_TITLES = ['对穴', '本经·表里·同名', '奇经八脉']
const rxName = ref('')
const rxRole = ref('主穴')
const rxSide = ref('双')

function addRxPoint(name: string, role = '配穴', side = '双') {
  const n = name.trim()
  if (!n) return
  if (props.doc.rx.points.some((p) => p.name === n)) return emit('notice', `「${n}」已在处方中`)
  props.doc.rx.points.push({ name: n, role, side, method: '', note: '' })
}

function addRx() {
  if (props.readonly) return
  const r = resolvePointName(rxName.value, NATIONAL_NAMES)
  if (r.ambiguous) return emit('notice', '简写匹配多个穴位，请从候选中选择')
  const n = r.name
  if (!n) return emit('notice', '请输入穴名')
  if (props.doc.rx.points.some((p) => p.name === n)) return emit('notice', `「${n}」已在处方中`)
  props.doc.rx.points.push({ name: n, role: rxRole.value, side: rxSide.value, method: '', note: '' })
  rxName.value = ''
  emit('notice', `已入方：${n}`)
}

function removeRx(i: number) {
  props.doc.rx.points.splice(i, 1)
}

function duoOn(pair: readonly [string, string]) {
  return pair.every((n) => props.doc.rx.points.some((p) => p.name === n))
}

function addDuo(pair: readonly [string, string]) {
  if (props.readonly) return
  const added: string[] = []
  const skip: string[] = []
  pair.forEach((n) => {
    if (props.doc.rx.points.some((p) => p.name === n)) {
      skip.push(n)
      return
    }
    props.doc.rx.points.push({ name: n, role: '主穴', side: '双', method: '', note: '' })
    added.push(n)
  })
  if (!added.length) return emit('notice', `「${pair.join('、')}」已在处方中`)
  emit('notice', `已入方：${added.join('＋')}${skip.length ? `（${skip.join('、')}已在方中）` : ''}`)
}

/* ---------------- 七 · 验效复察：VAS 差值 ---------------- */
const vas = computed(() => {
  const b = Number(props.doc.out.before) || 0
  const a = Number(props.doc.out.after) || 0
  const d = b - a
  if (!b && !a) return { text: '未评分', cls: '' }
  if (d > 0) return { text: `↓ ${d} 分 · ${d >= 4 ? '显效' : '有效'}`, cls: 'ok' }
  if (d === 0) return { text: '持平 · 复查辨证与取穴', cls: 'warn' }
  return { text: `↑ ${-d} 分 · 加重，需复察`, cls: 'bad' }
})

/** 评分指标候选：与辨经症状候选池同一口径（含舌象）；本诊已填指标排最前便于复用 */
const metricCandidates = computed(() =>
  symptomCandidates(props.doc.out.metric, ...symptomPoolOf(props.doc)),
)

function pickMetric(s: string) {
  if (props.readonly) return
  props.doc.out.metric = s
}

function setResponse(v: string | string[]) {
  props.doc.out.response = v as string
}

defineExpose({ scrollToStep, addRxPoint })
</script>

<template>
  <div ref="scroller" class="form-scroll" @scroll.passive="onScroll">
    <!-- ======================= 一 · 患者信息 ======================= -->
    <section id="sec1" class="sec">
      <header>
        <span class="no">一</span>
        <h2>患者信息</h2>
      </header>
      <div class="body bg-s1">
        <div class="reuse">
          <div class="rline">
            <b>{{ doc.meta.name || (kind === 'new' ? '新患者' : '未命名患者') }}</b>
            <span class="dim">{{ reuseDim }}</span>
            <span class="src" :class="{ off: kind === 'new' && !prev }">{{ reuseSrc }}</span>
          </div>
          <p class="rhint">{{ reuseHint }}</p>
        </div>

        <div class="row r4">
          <label class="f">
            <span>姓名</span>
            <input
              v-model="doc.meta.name"
              class="inp"
              placeholder="患者姓名"
              :disabled="readonly"
              @blur="emit('name-blur')"
            />
          </label>
          <label class="f">
            <span>性别</span>
            <select v-model="doc.meta.gender" class="inp" :disabled="readonly">
              <option>女</option>
              <option>男</option>
            </select>
          </label>
          <label class="f">
            <span>年龄</span>
            <input v-model="doc.meta.age" class="inp" type="number" min="0" max="120" placeholder="岁" :disabled="readonly" />
          </label>
          <label class="f">
            <span>诊次 / 日期</span>
            <span class="inline">
              <input
                v-model.number="doc.meta.visit"
                class="inp"
                type="number"
                min="1"
                max="999"
                style="width: 52px"
                :disabled="readonly"
              />
              <input v-model="doc.meta.date" class="inp" type="date" :disabled="readonly" />
            </span>
          </label>
          <label class="f">
            <span>职业 / 生活状态</span>
            <input v-model="doc.meta.occupation" class="inp" placeholder="如：居家照顾家人，劳累" :disabled="readonly" />
          </label>
        </div>

        <div class="sub">主症与症候结构（三步法：捕捉主症 → 展开群症 → 归纳剥离）</div>
        <label class="f">
          <span>主诉（主症 + 部位或脏腑 + 时间）</span>
          <input
            v-model="doc.chief.text"
            class="inp"
            placeholder="如：双小腿红疹瘙痒2年 / 面部痤疮10年 / 咳嗽伴气促3周"
            :disabled="readonly"
          />
        </label>

        <div class="sub">现病史与全身简况</div>
        <label class="f">
          <span>起病经过</span>
          <textarea
            v-model="doc.history.onset"
            class="inp"
            style="min-height: 96px"
            placeholder="起病时间、缓急、诱因、演变…"
            :disabled="readonly"
          />
        </label>
        <label class="f">
          <span>寒热 / 汗 / 食欲 / 二便 / 睡眠 / 情志</span>
          <textarea
            v-model="doc.exam.general"
            class="inp"
            placeholder="如：乏力、纳差、腹胀、大便黏腻、手足凉、易汗易怒；睡眠…"
            :disabled="readonly"
          />
        </label>
        <label class="f">
          <span>已诊治经过</span>
          <textarea
            v-model="doc.history.prior"
            class="inp"
            placeholder="如：自行外涂激素软膏缓解；复发后面积扩大；摔倒后瘀斑…"
            :disabled="readonly"
          />
        </label>
        <label class="f">
          <span>加重 / 缓解因素</span>
          <textarea
            v-model="doc.history.factors"
            class="inp"
            placeholder="遇寒、劳累、情志、饮食、昼夜时辰…"
            :disabled="readonly"
          />
        </label>
        <div class="row r2">
          <label class="f">
            <span>既往史</span>
            <textarea
              v-model="doc.history.past"
              class="inp"
              placeholder="高血压、脂肪肝、生育史；传染病史、手术史、过敏史…"
              :disabled="readonly"
            />
          </label>
          <label class="f">
            <span>用药史 / 过敏史</span>
            <textarea
              v-model="doc.history.meds"
              class="inp"
              placeholder="如：长期降压药；外用激素软膏；无药物过敏"
              :disabled="readonly"
            />
          </label>
        </div>

        <div class="f tp">
          <span>
            月经 / 婚育史
            <em class="tp-note">可自由输入；也可展开常用项点选（周期·量期·色质·兼症·婚育），未列的写入「自定义」</em>
          </span>
          <input
            v-model="doc.history.menses"
            class="inp"
            placeholder="如：月经 3–5/28，经前乳胀；已绝经，生育 1 子"
            :disabled="readonly"
          />
          <QuickPick
            v-model="doc.history.menses"
            path="history.menses"
            summary="常用月经婚育项（点击追加／再点移除）"
            :disabled="readonly"
          />
        </div>

        <div class="f tp">
          <span>舌象<em class="tp-note">可自由输入；也可展开常用项点选，未列的写入「自定义」</em><PrevFillBtn :doc="doc" :prev-doc="prevDoc" paths="exam.tongue" :disabled="readonly" label="↺ 上诊" @notice="emit('notice', $event)" /></span>
          <input v-model="doc.exam.tongue" class="inp" placeholder="如：舌尖红，薄白苔" :disabled="readonly" />
          <QuickPick
            v-model="doc.exam.tongue"
            path="exam.tongue"
            summary="常用舌象（点击追加／再点移除）"
            :disabled="readonly"
          />
        </div>
        <div class="f tp">
          <span>脉象<em class="tp-note">可自由输入；也可展开常用项点选，未列的写入「自定义」</em><PrevFillBtn :doc="doc" :prev-doc="prevDoc" paths="exam.pulse" :disabled="readonly" label="↺ 上诊" @notice="emit('notice', $event)" /></span>
          <input v-model="doc.exam.pulse" class="inp" placeholder="如：脉弦细，脉沉" :disabled="readonly" />
          <QuickPick
            v-model="doc.exam.pulse"
            path="exam.pulse"
            summary="常用脉象（点击追加／再点移除）"
            :disabled="readonly"
          />
        </div>

        <div class="sub red">禁忌与风险筛查 · 先筛后针</div>
        <Chips v-model="doc.exam.contra" :options="OPT.contra" :disabled="readonly" />
        <label class="f">
          <span>因此作出的调整<PrevFillBtn :doc="doc" :prev-doc="prevDoc" paths="exam.contraAdjust" :disabled="readonly" label="↺ 上诊" @notice="emit('notice', $event)" /></span>
          <input
            v-model="doc.exam.contraAdjust"
            class="inp"
            placeholder="例：妊娠 → 去合谷、三阴交及腰骶部穴"
            :disabled="readonly"
          />
        </label>
      </div>
    </section>

    <!-- ======================= 二 · 经络诊察 ======================= -->
    <ExamSection :doc="doc" :readonly="readonly" :prev="prev" :prev-doc="prevDoc" @notice="emit('notice', $event)" />

    <!-- ======================= 三 · 辨经 ======================= -->
    <DiffSection
      :doc="doc"
      :readonly="readonly"
      :prev="prev"
      :prev-doc="prevDoc"
      @notice="emit('notice', $event)"
      @prev-action="emit('prev-action', $event)"
    />

    <!-- ======================= 四 · 选经 ======================= -->
    <section id="sec4" class="sec">
      <header>
        <span class="no">四</span>
        <h2>选经</h2>
      </header>
      <div class="body bg-s4">
        <div class="exam-grid">
          <div class="exam-left">
            <article class="blk">
              <header>
                <span class="n">1</span>
                <h3>选经依据</h3><PrevFillBtn :doc="doc" :prev-doc="prevDoc" paths="sel.basis" :disabled="readonly" label="↺ 上诊" @notice="emit('notice', $event)" />
                <small>经脉间联系、器官组织所属、脏腑所主、是主病候，四者为选经的理论依据</small>
              </header>
              <Chips v-model="doc.sel.basis" :options="OPT.sel_basis" :disabled="readonly" />
            </article>

            <article class="blk">
              <header>
                <span class="n">2</span>
                <h3>选经方法</h3><PrevFillBtn :doc="doc" :prev-doc="prevDoc" :paths="['sel.method', 'sel.detail', 'sel.condition']" :disabled="readonly" label="↺ 上诊" @notice="emit('notice', $event)" />
                <small>本经、表里经、同名经、五行生克、开阖枢相配、奇经八脉六路</small>
              </header>
              <div class="aline">
                <label>路数</label>
                <Chips
                  :model-value="doc.sel.method"
                  :options="OPT.sel_method"
                  single
                  :disabled="readonly"
                  @update:model-value="setSelMethod"
                />
              </div>
              <div class="aline">
                <label>细则</label>
                <Chips v-model="doc.sel.detail" :options="OPT.sel_detail" :disabled="readonly" />
              </div>
              <label class="f">
                <span>选经条件核对</span>
                <input
                  v-model="doc.sel.condition"
                  class="inp"
                  placeholder="如：阳经见虚寒 → 取相表里阴经；阴经实热 → 取阳经泻实；虚实夹杂 → 阴阳并取"
                  :disabled="readonly"
                />
              </label>
            </article>

            <article class="blk">
              <header>
                <span class="n">3</span>
                <h3>治疗经脉</h3><PrevFillBtn :doc="doc" :prev-doc="prevDoc" :paths="['sel.main', 'sel.aux', 'sel.side', 'sel.why']" :disabled="readonly" label="↺ 上诊" @notice="emit('notice', $event)" />
                <small>治疗经脉一般取 1~3 条，复杂病例可增至 4~5 条；主次分明，不干涉未受邪之经</small>
              </header>
              <label class="f"><span>主经（单选）</span></label>
              <Chips
                :model-value="doc.sel.main"
                :options="MER12_IDS"
                :labels="MER12_LABELS"
                :dots="MER12_DOTS"
                single
                :disabled="readonly"
                @update:model-value="setSelMain"
              />
              <div class="aline">
                <label>辅经</label>
                <Chips
                  v-model="doc.sel.aux"
                  :options="MER_IDS"
                  :labels="MER_LABELS"
                  :dots="MER_DOTS"
                  :disabled="readonly"
                />
              </div>
              <div class="aline">
                <label>左右</label>
                <Chips
                  :model-value="doc.sel.side"
                  :options="OPT.side"
                  single
                  :disabled="readonly"
                  @update:model-value="setSelSide"
                />
              </div>
              <label class="f">
                <span>选经理由</span>
                <input
                  v-model="doc.sel.why"
                  class="inp"
                  placeholder="如：病在手足太阴、阳明，取太阴健脾化湿，阳明通腑；针刺辅助止痒"
                  :disabled="readonly"
                />
              </label>
            </article>

            <article class="blk">
              <header>
                <span class="n">4</span>
                <h3>治法与目标</h3><PrevFillBtn :doc="doc" :prev-doc="prevDoc" :paths="['sel.principle', 'sel.goal']" :disabled="readonly" label="↺ 上诊" @notice="emit('notice', $event)" />
              </header>
              <label class="f">
                <span>治法</span>
                <input
                  v-model="doc.sel.principle"
                  class="inp"
                  placeholder="如：健脾化湿、疏风止痒；清热化湿、通腑消痤"
                  :disabled="readonly"
                />
              </label>
              <label class="f">
                <span>治疗目标</span>
                <input
                  v-model="doc.sel.goal"
                  class="inp"
                  placeholder="如：止痒、皮损消退；减少痤疮、排便通畅"
                  :disabled="readonly"
                />
              </label>
            </article>
          </div>

          <!-- 右侧选经汇总 -->
          <aside class="exam-side">
            <div class="sub core">
              <span>选经汇总（治疗经脉对照）</span>
              <span class="fcount">{{ selMers.length }} 经</span>
            </div>
            <div class="list">
              <p v-if="!selMers.length" class="empty">
                尚未选定治疗经脉：主经单选，辅经按需勾选（一般 1~3 条，复杂可 4~5 条）。
              </p>
              <template v-else>
                <div class="finding">
                  <div class="fbody">
                    <div class="diff-line">依据：{{ selHead.basis }}</div>
                    <div class="diff-line">路数：{{ selHead.method }}{{ selHead.detail }}</div>
                    <div class="diff-line">治法：{{ selHead.principle }} · 目标：{{ selHead.goal }}</div>
                    <div v-if="selHead.reason" class="diff-line">理由：{{ selHead.reason }}</div>
                  </div>
                </div>
                <div v-for="c in selCards" :key="c.m" class="finding">
                  <div class="fhead">
                    <span class="mchip" :class="{ pri: c.main }">
                      <i class="dot" :style="{ background: c.color }"></i>{{ c.name }}{{ c.main ? ' · 主经' : ' · 辅经' }}
                    </span>
                    <span v-if="c.fromBadge" class="mchip" :class="{ pri: c.fromPri }">{{ c.fromBadge }}</span>
                  </div>
                  <div class="fbody">
                    <div class="diff-line">
                      诊察：
                      <template v-if="c.n">
                        <b>{{ c.n }}</b> 条{{ c.linked ? ' · 含主症相关' : '' }}支撑
                      </template>
                      <template v-else>第二节无此经记录</template>
                    </div>
                    <div class="diff-line">
                      处方：
                      <template v-if="c.rxCount">
                        <b>{{ c.rxCount }}</b> 穴：{{ c.rxLabel }}
                      </template>
                      <template v-else>{{ c.hasRx ? '本经暂无穴位入方' : '处方尚未选穴' }}</template>
                    </div>
                  </div>
                </div>
              </template>
            </div>
            <p v-if="selGap" class="hint">{{ selGap }}</p>
            <p class="hint">
              自动汇总自左列：选经依据与路数、治疗经脉勾选，并对照第二节的诊察支撑与处方入穴情况——看每条治疗经是否察有所据、穴有落地。
            </p>
          </aside>
        </div>
      </div>
    </section>

    <!-- ======================= 五 · 选穴配穴 ======================= -->
    <section id="sec5" class="sec">
      <header>
        <span class="no">五</span>
        <h2>选穴配穴</h2>
      </header>
      <div class="body bg-s5">
        <article class="blk">
          <header>
            <span class="n">1</span>
            <h3>常用对穴</h3>
            <small>点一下，两穴一起入方；对穴两穴一组，针对病机，主次分明</small>
          </header>
          <div v-for="(group, gi) in DUI_LAYOUT" :key="gi" class="aline">
            <label class="dui-lab">{{ DUI_TITLES[gi] || '' }}</label>
            <div class="chips">
              <button
                v-for="pair in group"
                :key="pair.join('＋')"
                type="button"
                class="chip"
                :class="{ on: duoOn(pair) }"
                :disabled="readonly"
                @click="addDuo(pair)"
              >
                {{ pair.join('＋') }}
              </button>
            </div>
          </div>
          <p class="hint">入方后可在下方处方里改主穴/配穴、左右，或点 × 删掉；对穴照病机配，不必凑穴。</p>
        </article>

        <article class="blk">
          <header>
            <span class="n">2</span>
            <h3>针灸处方</h3>
            <small>针对病经起主要调节作用的为主穴（1~2 个）；增效或起平衡作用的为配穴（3~5 个）</small>
          </header>
          <div class="upstroke">
            <b>上诊处方</b>
            <span class="v">{{ prev ? prev.rxText : '—' }}</span>
            <span class="grow" />
            <button type="button" class="btn sm" :disabled="readonly" @click="emit('prev-action', 'rx')">
              带入（再逐穴核对）
            </button>
          </div>
          <div class="inline rx-add">
            <PointInput v-model="rxName" placeholder="穴名，如：尺泽" :disabled="readonly" @submit="addRx" />
            <select v-model="rxRole" class="inp" style="flex: 0 0 88px" :disabled="readonly">
              <option>主穴</option>
              <option>配穴</option>
              <option>反应点</option>
            </select>
            <select v-model="rxSide" class="inp" style="flex: 0 0 78px" :disabled="readonly">
              <option>双</option>
              <option>左</option>
              <option>右</option>
              <option>患侧</option>
              <option>健侧</option>
              <option>—</option>
            </select>
            <button type="button" class="btn primary" :disabled="readonly" @click="addRx">入方</button>
          </div>
          <div class="pillrow">
            <span v-if="!doc.rx.points.length" class="empty">尚未选穴 —— 可直接输入穴名回车入方。</span>
            <span v-for="(p, i) in doc.rx.points" :key="p.name" class="pill" :title="p.note || undefined">
              <b>{{ p.name }}</b><i v-if="p.method" class="pmtag">{{ p.method }}</i>{{ p.side && p.side !== '—' ? `${p.side}·` : '' }}{{ p.role }}
              <button type="button" title="移出处方" :disabled="readonly" @click="removeRx(i)">×</button>
            </span>
          </div>
          <p class="hint">
            单穴情形：症简、病轻、病程短，或只涉皮脉肉筋骨某一层，取单穴即可（如风热咳嗽取经渠、鱼际）；复杂病情才配穴。
          </p>
        </article>

        <article class="blk">
          <header>
            <span class="n">3</span>
            <h3>配穴法与穴类</h3><PrevFillBtn :doc="doc" :prev-doc="prevDoc" :paths="['rx.combos', 'rx.classes', 'rx.rationale']" :disabled="readonly" label="↺ 上诊" @notice="emit('notice', $event)" />
            <small>本经（原合·郄合·合络·原郄·合井·五输子母）、表里经（原合·原络·合井）、同名经（原原·络络·合合）、奇经八脉</small>
          </header>
          <div class="aline">
            <label>配穴法</label>
            <Chips v-model="doc.rx.combos" :options="OPT.combos" :disabled="readonly" />
          </div>
          <div class="aline">
            <label>穴类</label>
            <Chips v-model="doc.rx.classes" :options="OPT.acu_class" :disabled="readonly" />
          </div>
          <label class="f">
            <span>方义</span>
            <input
              v-model="doc.rx.rationale"
              class="inp"
              placeholder="如：尺泽合穴调气机，太渊原穴补肺气，阴陵泉同名经合穴化湿"
              :disabled="readonly"
            />
          </label>
        </article>
      </div>
    </section>

    <!-- ======================= 六 · 施术方案 ======================= -->
    <section id="sec6" class="sec">
      <header>
        <span class="no">六</span>
        <h2>施术方案</h2>
      </header>
      <div class="body bg-s6">
        <div class="prev-fill-line"><PrevFillBtn :doc="doc" :prev-doc="prevDoc" :paths="['op.position', 'op.technique', 'op.techniques', 'op.retention', 'op.rounds', 'op.moxa', 'op.moxaDose', 'op.others', 'op.otherNote', 'op.incident']" :disabled="readonly" label="带入上诊施术方案" @notice="emit('notice', $event)" /></div>
        <div class="row r2">
          <label class="f">
            <span>体位</span>
            <select v-model="doc.op.position" class="inp" :disabled="readonly">
              <option value="">选择…</option>
              <option v-for="p in POSITIONS" :key="p" :value="p">{{ p }}</option>
            </select>
          </label>
          <label class="f">
            <span>补泻手法</span>
            <input
              v-model="doc.op.technique"
              class="inp"
              placeholder="如：虚证用补、实证用泻；可写迎随补泻 + 平补平泻"
              :disabled="readonly"
            />
          </label>
        </div>
        <label class="f"><span>手法（多选）</span></label>
        <Chips v-model="doc.op.techniques" :options="OPT.techniques" :disabled="readonly" />
        <div class="pm-block">
          <div class="sub">
            逐穴刺法
            <small>个别穴用点刺 / 刺络放血 / 艾灸 / 火针等不同做法时写这里；未选＝按上方通用手法（毫针），留针 / 行针只对毫针穴生效</small>
          </div>
          <div class="pm-list">
            <span v-if="!doc.rx.points.length" class="empty">
              先在上方「五 · 选穴配穴」入方（如身柱、合谷）；入方后这里逐穴指定刺法，未指定的按上方通用手法。
            </span>
            <div v-for="p in doc.rx.points" :key="p.name" class="pm-row">
              <span class="pn">{{ p.name }}</span>
              <select v-model="p.method" :class="{ on: !!p.method }" :disabled="readonly">
                <option value="">同上方手法</option>
                <option v-for="m in POINT_METHODS" :key="m" :value="m">{{ m }}</option>
              </select>
              <input
                v-model="p.note"
                class="inp"
                :placeholder="pmPlaceholder(p.method)"
                :disabled="readonly"
              />
            </div>
          </div>
        </div>
        <div class="row r2">
          <label class="f">
            <span>留针（分钟）</span>
            <input v-model.number="doc.op.retention" class="inp" type="number" min="0" max="180" :disabled="readonly" />
          </label>
          <label class="f">
            <span>行针（次）</span>
            <input v-model.number="doc.op.rounds" class="inp" type="number" min="0" max="20" :disabled="readonly" />
          </label>
        </div>
        <div class="row r2">
          <label class="f">
            <span>灸法</span>
            <select v-model="doc.op.moxa" class="inp" :disabled="readonly">
              <option value="">选择…</option>
              <option v-for="m in MOXA" :key="m" :value="m">{{ m }}</option>
            </select>
          </label>
          <label class="f">
            <span>灸量 / 部位</span>
            <PointInput v-model="doc.op.moxaDose" placeholder="如：肾俞、命门每穴2壮" append-mode :disabled="readonly" />
          </label>
        </div>
        <label class="f"><span>其他疗法</span></label>
        <Chips v-model="doc.op.others" :options="OPT.others" :disabled="readonly" />
        <div class="row r2">
          <label class="f">
            <span>参数 / 操作说明</span>
            <input v-model="doc.op.otherNote" class="inp" :disabled="readonly" />
          </label>
          <label class="f">
            <span>异常情况与处理</span>
            <input v-model="doc.op.incident" class="inp" placeholder="无则填「无」" :disabled="readonly" />
          </label>
        </div>
      </div>
    </section>

    <!-- ======================= 七 · 验效复察 ======================= -->
    <section id="sec7" class="sec">
      <header>
        <span class="no">七</span>
        <h2>验效复察</h2>
      </header>
      <div class="body bg-s7">
        <div class="upstroke">
          <b>上诊针后</b>
          <span class="v">{{ prev ? `针前 ${prev.vasBefore} → 针后 ${prev.vasAfter}` : '—' }}</span>
          <span class="grow" />
          <button type="button" class="btn sm" :disabled="readonly" @click="emit('prev-action', 'vas')">
            针前接上诊针后
          </button>
        </div>
        <p class="hint">
          主症程度按 0（无）～10（最重）评分：先写明评分指标（如瘙痒、皮损面积、痤疮计数、排便次数），再记治前/治后；不必局限于疼痛。
        </p>
        <label class="f">
          <span>评分指标<PrevFillBtn :doc="doc" :prev-doc="prevDoc" paths="out.metric" :disabled="readonly" label="↺ 上诊" @notice="emit('notice', $event)" /></span>
          <input
            v-model="doc.out.metric"
            class="inp"
            placeholder="如：瘙痒程度 / 皮损面积 / 痤疮计数 / 排便次数"
            :disabled="readonly"
          />
        </label>
        <div v-if="metricCandidates.length" class="metric-pool">
          <small>症状 / 舌象候选 · 点选填入，也可直接输入自定义指标</small>
          <div class="chips">
            <button
              v-for="s in metricCandidates"
              :key="s"
              type="button"
              class="chip"
              :class="{ on: doc.out.metric === s }"
              :disabled="readonly"
              @click="pickMetric(s)"
            >{{ s }}</button>
          </div>
        </div>
        <div class="vrow">
          <span>治前</span>
          <input v-model.number="doc.out.before" type="range" min="0" max="10" :disabled="readonly" />
          <output>{{ doc.out.before }}</output>
        </div>
        <div class="vrow">
          <span>治后</span>
          <input v-model.number="doc.out.after" type="range" min="0" max="10" :disabled="readonly" />
          <output>{{ doc.out.after }}</output>
        </div>
        <div class="delta" :class="vas.cls">{{ vas.text }}</div>
        <label class="f">
          <span>发作频率 / 伴随症状变化<PrevFillBtn :doc="doc" :prev-doc="prevDoc" paths="out.frequency" :disabled="readonly" label="↺ 上诊" @notice="emit('notice', $event)" /></span>
          <input
            v-model="doc.out.frequency"
            class="inp"
            placeholder="如：每日瘙痒 → 夜间偶痒；皮疹面积缩小；排便每周2次 → 每日1次"
            :disabled="readonly"
          />
        </label>
        <label class="f"><span>综合疗效<PrevFillBtn :doc="doc" :prev-doc="prevDoc" paths="out.response" :disabled="readonly" label="↺ 上诊" @notice="emit('notice', $event)" /></span></label>
        <Chips
          :model-value="doc.out.response"
          :options="OPT.response"
          single
          :disabled="readonly"
          @update:model-value="setResponse"
        />
        <label class="f">
          <span>经络复察变化<PrevFillBtn :doc="doc" :prev-doc="prevDoc" paths="out.examChange" :disabled="readonly" label="↺ 上诊" @notice="emit('notice', $event)" /></span>
          <textarea
            v-model="doc.out.examChange"
            class="inp"
            placeholder="结节大小硬度、条索张力、皮温、血络色泽、俞募与原穴反应前后对比"
            :disabled="readonly"
          />
        </label>
        <div class="row r2">
          <label class="f">
            <span>频次<PrevFillBtn :doc="doc" :prev-doc="prevDoc" paths="out.freq" :disabled="readonly" label="↺ 上诊" @notice="emit('notice', $event)" /></span>
            <select v-model="doc.out.freq" class="inp" :disabled="readonly">
              <option value="">选择…</option>
              <option v-for="f in FREQ" :key="f" :value="f">{{ f }}</option>
            </select>
          </label>
          <label class="f">
            <span>疗程<PrevFillBtn :doc="doc" :prev-doc="prevDoc" paths="out.course" :disabled="readonly" label="↺ 上诊" @notice="emit('notice', $event)" /></span>
            <input v-model="doc.out.course" class="inp" placeholder="如：10次/疗程" :disabled="readonly" />
          </label>
        </div>
        <label class="f"><span>医嘱<PrevFillBtn :doc="doc" :prev-doc="prevDoc" paths="out.advice" :disabled="readonly" label="↺ 上诊" @notice="emit('notice', $event)" /></span></label>
        <Chips v-model="doc.out.advice" :options="OPT.advice" :disabled="readonly" />
        <label class="f">
          <span>医嘱补充<PrevFillBtn :doc="doc" :prev-doc="prevDoc" paths="out.adviceNote" :disabled="readonly" label="↺ 上诊" @notice="emit('notice', $event)" /></span>
          <input v-model="doc.out.adviceNote" class="inp" :disabled="readonly" />
        </label>
        <label class="f">
          <span>下次复诊察经重点<PrevFillBtn :doc="doc" :prev-doc="prevDoc" paths="out.nextFocus" :disabled="readonly" label="↺ 上诊" @notice="emit('notice', $event)" /></span>
          <textarea
            v-model="doc.out.nextFocus"
            class="inp"
            placeholder="症状变化 → 再察经 → 辨证修正 → 调穴调法 → 疗效"
            :disabled="readonly"
          />
        </label>

        <div class="photos-wrap" :class="{ ro: readonly }">
          <CasePhotos
            v-model:photos="doc.photos"
            :guid="guid"
            @dirty="emit('dirty')"
            @notice="emit('notice', $event)"
          />
        </div>

        <label class="f">
          <span>医师签名</span>
          <input v-model="doc.meta.doctor" class="inp" placeholder="签名" :disabled="readonly" />
        </label>
      </div>
    </section>
  </div>
</template>

<style scoped>
.form-scroll {
  height: 100%;
  overflow-y: auto;
  padding: 12px 16px 40px;
  scroll-behavior: smooth;
  box-sizing: border-box;
}
.sec {
  border: 1px solid var(--border);
  border-radius: 8px;
  margin-bottom: 14px;
  background: var(--bg);
  scroll-margin-top: 8px;
  box-shadow: 0 1px 2px rgba(20, 24, 31, 0.05);
}
.sec > header {
  display: flex;
  align-items: baseline;
  gap: 9px;
  flex-wrap: wrap;
  padding: 9px 14px;
  border-bottom: 1px solid var(--border);
  background: var(--bg-2);
  border-radius: 8px 8px 0 0;
}
.sec > header .no {
  width: 20px;
  height: 20px;
  flex: none;
  border-radius: 50%;
  background: var(--accent);
  color: #fff;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  font-size: 11px;
  align-self: center;
}
.sec > header h2 {
  margin: 0;
  font-size: 14px;
}
.body {
  padding: 12px 14px;
  display: flex;
  flex-direction: column;
  gap: 11px;
  border-radius: 0 0 8px 8px;
}
.bg-s1 {
  background: var(--bg);
}
.bg-s4 {
  background: #faf5e1;
}
.bg-s5 {
  background: #f2ecf8;
}
.bg-s6 {
  background: #fbeedd;
}
.bg-s7 {
  background: #e2f2ef;
}
@media (prefers-color-scheme: dark) {
  .bg-s4 {
    background: color-mix(in srgb, #8a6d1f 12%, var(--bg));
  }
  .bg-s5 {
    background: color-mix(in srgb, #6b4c9a 12%, var(--bg));
  }
  .bg-s6 {
    background: color-mix(in srgb, #a05a1f 12%, var(--bg));
  }
  .bg-s7 {
    background: color-mix(in srgb, #2b7a72 12%, var(--bg));
  }
}

/* ---- 沿用条 ---- */
.reuse {
  border: 1px solid color-mix(in srgb, var(--gold, #8f6f1e) 38%, var(--border));
  border-radius: 7px;
  background: color-mix(in srgb, var(--gold, #8f6f1e) 5%, var(--bg));
  padding: 8px 10px;
  display: flex;
  flex-direction: column;
  gap: 5px;
}
.reuse .rline {
  display: flex;
  align-items: baseline;
  gap: 8px;
  flex-wrap: wrap;
  min-width: 0;
}
.reuse .rline b {
  font-size: 13.5px;
}
.reuse .rline .dim {
  font-size: 11.5px;
  color: var(--text-2);
}
.reuse .rline .src {
  font-size: 10.5px;
  color: var(--gold, #8f6f1e);
  border: 1px solid color-mix(in srgb, var(--gold, #8f6f1e) 40%, var(--border));
  border-radius: 999px;
  padding: 0 7px;
  background: color-mix(in srgb, var(--gold, #8f6f1e) 7%, var(--bg));
}
.reuse .rline .src.off {
  color: var(--text-2);
  border-color: var(--border);
  background: var(--bg);
}
.reuse .rhint {
  margin: 0;
  font-size: 11px;
  color: var(--text-2);
  line-height: 1.6;
}

/* ---- 字段 ---- */
.f {
  display: flex;
  flex-direction: column;
  gap: 3px;
  min-width: 0;
}
.f > span {
  font-size: 11px;
  color: var(--text-2);
}
.tp-note {
  font-style: normal;
  font-size: 10.5px;
  color: var(--text-2);
  opacity: 0.8;
  margin-left: 7px;
}
.inp {
  width: 100%;
  border: 1px solid var(--border);
  border-radius: 6px;
  background: var(--bg);
  color: var(--text);
  padding: 6px 9px;
  outline: none;
  min-height: 32px;
  font-size: 13px;
  font-family: inherit;
  box-sizing: border-box;
}
.inp:focus {
  border-color: var(--accent);
}
.inp:disabled {
  opacity: 0.78;
  cursor: default;
}
textarea.inp {
  resize: vertical;
  min-height: 54px;
  line-height: 1.5;
}
.row {
  display: grid;
  gap: 9px;
}
.r2 {
  grid-template-columns: repeat(2, minmax(0, 1fr));
}
.r4 {
  /* 姓名 / 性别 / 年龄 / 诊次·日期 / 职业·生活状态（姓名、日期比原来窄，腾出职业栏） */
  grid-template-columns: minmax(96px, 0.8fr) 64px 62px minmax(150px, 1fr) minmax(180px, 1.5fr);
}
.inline {
  display: flex;
  gap: 6px;
  align-items: center;
}
.inline .inp {
  min-width: 0;
}
.sub {
  font-size: 11.5px;
  font-weight: 600;
  color: var(--text-2);
  border-left: 3px solid var(--border);
  padding-left: 7px;
  margin-top: 4px;
}
.sub.red,
.sub.danger {
  border-left-color: var(--danger);
  color: var(--danger);
}

/* ---- 双栏（辨经式布局，选经汇总用） ---- */
.exam-grid {
  display: grid;
  grid-template-columns: minmax(0, 1fr) 392px;
  gap: 14px;
  align-items: start;
}
.exam-left {
  display: flex;
  flex-direction: column;
  gap: 11px;
  min-width: 0;
}
.exam-side {
  position: sticky;
  top: 10px;
  max-height: calc(100vh - 170px);
  overflow: auto;
  border: 1px solid var(--border);
  border-radius: 8px;
  background: var(--bg-2);
  padding: 10px;
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.exam-side .sub.core {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 6px;
  border-left-color: var(--gold, #8f6f1e);
  color: var(--gold, #8f6f1e);
}
.fcount {
  font-size: 11px;
  font-weight: 400;
  color: var(--text-2);
  flex: none;
  white-space: nowrap;
}
.blk {
  border: 1px solid var(--border);
  border-left: 4px solid var(--accent);
  border-radius: 7px;
  padding: 10px 11px;
  display: flex;
  flex-direction: column;
  gap: 8px;
  background: var(--bg);
  min-width: 0;
}
.blk > header {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}
.blk > header .n {
  width: 22px;
  height: 22px;
  border-radius: 50%;
  background: var(--accent);
  color: #fff;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  font-size: 11px;
  flex: none;
}
.blk > header h3 {
  margin: 0;
  font-size: 13px;
}
.blk > header small {
  font-size: 11px;
  color: var(--text-2);
  flex: 1;
  min-width: 180px;
}
.aline {
  display: flex;
  align-items: flex-start;
  gap: 8px;
  flex-wrap: wrap;
}
.aline > label {
  font-size: 11px;
  color: var(--text-2);
  padding-top: 7px;
  flex: none;
  min-width: 58px;
  white-space: nowrap;
  padding-right: 4px;
}
.aline > label.dui-lab {
  width: 92px;
  min-width: 92px;
}
.blk .aline :deep(.chips),
.blk .aline > .chips {
  flex: 1;
  min-width: 0;
}
.hint {
  margin: 0;
  font-size: 11px;
  color: var(--text-2);
  line-height: 1.6;
}
.upstroke {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  font-size: 11.5px;
  color: var(--text-2);
  background: var(--bg-2);
  border-radius: 6px;
  padding: 6px 9px;
}
.upstroke b {
  color: var(--text-2);
  font-weight: 400;
  flex: none;
}
.upstroke .v {
  color: var(--text);
}
.upstroke .grow {
  flex: 1;
  min-width: 8px;
}

/* ---- 选经汇总卡片 ---- */
.list {
  border: 1px dashed var(--border);
  border-radius: 7px;
  padding: 7px;
  display: flex;
  flex-direction: column;
  gap: 5px;
  background: var(--bg);
}
.empty {
  margin: 0;
  font-size: 11.5px;
  color: var(--text-2);
  padding: 2px;
  line-height: 1.6;
}
.finding {
  display: flex;
  flex-direction: column;
  gap: 4px;
  padding: 6px 7px;
  border-radius: 5px;
  background: var(--bg-2);
}
.fhead {
  display: flex;
  align-items: center;
  gap: 5px;
  flex-wrap: wrap;
}
.fbody {
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.diff-line {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 4px;
  font-size: 11.5px;
  color: var(--text-2);
  line-height: 1.5;
}
.diff-line b {
  color: var(--text);
  font-weight: 600;
}
.mchip {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  font-size: 10px;
  line-height: 1;
  border: 1px solid var(--border);
  border-radius: 999px;
  padding: 3px 6px;
  background: var(--bg);
  color: var(--text-2);
  white-space: nowrap;
}
.mchip.pri {
  color: var(--gold, #8f6f1e);
  border-color: color-mix(in srgb, var(--gold, #8f6f1e) 45%, var(--border));
  background: color-mix(in srgb, var(--gold, #8f6f1e) 8%, var(--bg));
  font-weight: 600;
}
.mchip .dot {
  width: 5px;
  height: 5px;
  border-radius: 50%;
  flex: none;
  opacity: 0.85;
}

/* ---- 对穴 chip（与 Chips.vue 同视觉，独立按钮组） ---- */
.chips {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  flex: 1;
  min-width: 0;
}
.chip {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 3px 9px;
  font-size: 12px;
  border-radius: 999px;
  border: 1px solid var(--border);
  background: var(--bg);
  color: var(--text-2);
  cursor: pointer;
  transition: background 0.12s, color 0.12s, border-color 0.12s;
  white-space: nowrap;
  font-family: inherit;
}
.chip:hover:not(:disabled) {
  border-color: var(--accent);
  color: var(--text);
}
.chip.on {
  background: var(--accent);
  border-color: var(--accent);
  color: #fff;
}
.chip:disabled {
  cursor: default;
  opacity: 0.75;
}
.metric-pool {
  display: flex;
  flex-direction: column;
  gap: 5px;
  border: 1px dashed var(--border);
  border-radius: 7px;
  padding: 7px 8px;
  background: var(--bg-2);
}
.metric-pool small {
  font-size: 11px;
  color: var(--text-2);
}
.f > span .prev-fill, .blk > header .prev-fill, .prev-fill-line .prev-fill {
  margin-left: 6px;
  vertical-align: middle;
}
.prev-fill-line {
  display: flex;
  justify-content: flex-end;
}

/* ---- 处方 ---- */
.rx-add > :first-child {
  flex: 1;
  min-width: 120px;
}
.pillrow {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
  padding: 6px;
  border: 1px dashed var(--border);
  border-radius: 6px;
  min-height: 34px;
  box-sizing: border-box;
  background: var(--bg);
}
.pill {
  border: 1px solid var(--border);
  background: var(--bg-2);
  border-radius: 999px;
  padding: 3px 9px;
  font-size: 11.5px;
  display: inline-flex;
  align-items: center;
  gap: 5px;
}
.pill b {
  font-weight: 600;
}
.pill button {
  border: 0;
  background: transparent;
  color: var(--text-2);
  padding: 0 1px;
  font-size: 12px;
  line-height: 1;
  cursor: pointer;
}
.pill button:hover:not(:disabled) {
  color: var(--danger);
}
.pill button:disabled {
  cursor: default;
  opacity: 0.5;
}
.pill .pmtag {
  font-style: normal;
  font-size: 10.5px;
  font-weight: 600;
  color: var(--accent);
  background: color-mix(in srgb, var(--accent) 12%, var(--bg));
  border-radius: 4px;
  padding: 0 4px;
}
/* ---- 六 · 逐穴刺法（点刺 / 刺络放血 / 艾灸 / 火针…，逐穴覆盖上方通用手法） ---- */
.pm-block {
  display: flex;
  flex-direction: column;
  gap: 5px;
}
.pm-block .sub {
  border-left: 0;
  padding-left: 0;
  margin-top: 0;
  font-size: 11.5px;
  font-weight: 600;
  color: var(--text-2);
}
.pm-block .sub small {
  font-weight: 400;
  color: var(--text-2);
  margin-left: 6px;
  font-size: 11px;
}
.pm-list {
  display: flex;
  flex-direction: column;
  gap: 4px;
  border-left: 2px solid var(--gold, #8f6f1e);
  padding-left: 7px;
}
.pm-list .empty {
  font-size: 11.5px;
  color: var(--text-2);
  line-height: 1.6;
}
.pm-row {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}
.pm-row .pn {
  font-size: 12px;
  font-weight: 600;
  min-width: 58px;
  white-space: nowrap;
}
.pm-row select {
  flex: none;
  width: 126px;
  min-height: 28px;
  padding: 3px 6px;
  border: 1px solid var(--border);
  border-radius: 4px;
  background: var(--bg);
  font-size: 11.5px;
  font-family: inherit;
  color: var(--text);
}
.pm-row select.on {
  border-color: var(--accent);
  color: var(--accent);
  font-weight: 600;
}
.pm-row input.inp {
  flex: 1 1 170px;
  width: auto;
  min-width: 170px;
  min-height: 28px;
  padding: 3px 7px;
  font-size: 11.5px;
}
.btn {
  border: 1px solid var(--border);
  background: var(--bg);
  color: var(--text);
  border-radius: 6px;
  padding: 5px 11px;
  font-size: 12px;
  cursor: pointer;
  white-space: nowrap;
  font-family: inherit;
}
.btn.sm {
  padding: 3px 8px;
  font-size: 11px;
}
.btn.primary {
  background: var(--accent);
  border-color: var(--accent);
  color: #fff;
}
.btn:hover:not(:disabled) {
  border-color: var(--accent);
}
.btn:disabled {
  opacity: 0.5;
  cursor: default;
}

/* ---- VAS ---- */
.vrow {
  display: flex;
  align-items: center;
  gap: 9px;
}
.vrow span {
  width: 34px;
  font-size: 12px;
  color: var(--text-2);
}
.vrow input[type='range'] {
  flex: 1;
  accent-color: var(--accent);
}
.vrow output {
  width: 20px;
  text-align: center;
  font-variant-numeric: tabular-nums;
}
.delta {
  font-size: 12px;
  font-weight: 600;
}
.delta.ok {
  color: #2f855a;
}
.delta.warn {
  color: #b7791f;
}
.delta.bad {
  color: var(--danger);
}

.photos-wrap.ro {
  pointer-events: none;
  opacity: 0.85;
}

@media (max-width: 1080px) {
  .exam-grid {
    grid-template-columns: minmax(0, 1fr);
  }
  .exam-side {
    position: static;
    max-height: none;
  }
}
@media (max-width: 720px) {
  .r4 {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }
}
@media (max-width: 560px) {
  .r2,
  .r4 {
    grid-template-columns: 1fr;
  }
}
</style>
