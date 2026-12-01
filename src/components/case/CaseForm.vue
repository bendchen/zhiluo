<script setup lang="ts">
// 六步病例表单。所有字段直接读写父组件传入的 `doc`（对象身份不变，Vue 不会报警告），
// 脏标记与保存由 `CaseStudio` 用深度 watch 统一负责 —— 这里只管录入。
import { computed, ref } from 'vue'
import {
  ADVICE, ALL_M, COMBOS, CONTRA, F_TYPES, FREQ, LAYERS, MECH_TPL, MOXA, MOXA_FEEL,
  NATURES, OTHERS, PAIRS, POSITIONS, P_INDEX, QUALITIES, REGIONS, RULES, SAME, STEPS, TECHS,
  TRIGGERS, mById, mColor, mName, mShort,
} from '../../case/data.ts'
import type { CaseDoc } from '../../case/types.ts'
import Chips from './Chips.vue'
import FieldBox from './FieldBox.vue'
import NumStep from './NumStep.vue'
import PointInput from './PointInput.vue'
import { resolvePointName } from '../../case/point-search.ts'
import { NATIONAL_ALIAS, NATIONAL_INDEX, NATIONAL_NAMES } from '../../case/national-points.ts'

const props = defineProps<{ doc: CaseDoc; step: number }>()
const emit = defineEmits<{
  (e: 'step-change', i: number): void
  (e: 'notice', msg: string): void
  /** 姓名框失焦：让外壳检查同名（只在未建篇的新病例上有意义） */
  (e: 'name-blur'): void
}>()

/** 经脉 chip 的分组（与原向导一致：手三阴/手三阳/足三阴/足三阳/奇经） */
const MER_GROUPS = [
  ['手三阴', ['LU', 'PC', 'HT']],
  ['手三阳', ['LI', 'TE', 'SI']],
  ['足三阴', ['SP', 'LR', 'KI']],
  ['足三阳', ['ST', 'BL', 'GB']],
  ['奇经', ['CV', 'GV', 'CH', 'DAI', 'YINQ', 'YANGQ', 'YINW', 'YANGW']],
] as const

const merLabels = Object.fromEntries(ALL_M.map((m) => [m.id, m.short]))
const merDots = Object.fromEntries(ALL_M.map((m) => [m.id, mColor(m.id)]))
// 候选与归经以 2006 版国标穴位表为准（图谱用的 P_INDEX 仍保留在 data.ts）
const POINT_NAMES = NATIONAL_NAMES

/* ---------------- 滚动定位 + 当前步 ---------------- */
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
  for (let i = 1; i <= 6; i++) {
    const el = box.querySelector(`#sec${i}`) as HTMLElement | null
    if (el && el.getBoundingClientRect().top <= top) cur = i - 1
  }
  if (cur !== props.step) emit('step-change', cur)
}

defineExpose({ scrollToStep, addRxPoint })

/** 穴位代码/归经查表：规范名 → 图谱旧索引 → 别名归一（老病例里的「耳禾髎」等旧写法） */
function pointMeta(name: string) {
  return NATIONAL_INDEX[name] || P_INDEX[name]
    || NATIONAL_INDEX[NATIONAL_ALIAS[name]] || undefined
}

/* ---------------- 察经：反应记录器 ---------------- */
const fPoint = ref('')
const fTypes = ref<string[]>([])
const fNote = ref('')

function addFinding() {
  const r = resolvePointName(fPoint.value, POINT_NAMES)
  if (r.ambiguous) return emit('notice', '简写匹配多个穴位，请从候选中选择')
  const name = r.name
  if (!name) return emit('notice', '请先填写腧穴或部位')
  if (!fTypes.value.length) return emit('notice', '请至少选择一种反应类型')
  props.doc.exam.findings.push({
    point: name,
    mer: pointMeta(name)?.mer || 'EX',
    types: [...fTypes.value],
    note: fNote.value.trim(),
  })
  fPoint.value = ''
  fTypes.value = []
  fNote.value = ''
}

function removeFinding(i: number) {
  props.doc.exam.findings.splice(i, 1)
}

function moveFinding(i: number, d: number) {
  const a = props.doc.exam.findings
  const j = i + d
  if (j < 0 || j >= a.length) return
  ;[a[i], a[j]] = [a[j], a[i]]
}

/* ---------------- 选穴：处方记录器 ---------------- */
const rxPoint = ref('')
const rxRole = ref('配穴')
const rxNote = ref('')

/** 加入处方：`name` 可来自输入框，也可从图谱点穴 / 特定穴「＋」直接调 */
function addRxPoint(name: string, role = '配穴', rationale = '') {
  const n = name.trim()
  if (!n) return
  const p = pointMeta(n)
  if (props.doc.rx.points.some((x) => x.name === n)) return emit('notice', `「${n}」已在处方中`)
  props.doc.rx.points.push({ name: n, code: p?.code || 'EX', mer: p?.mer || 'EX', role, rationale })
}

function addRxFromInput() {
  const r = resolvePointName(rxPoint.value, POINT_NAMES)
  if (r.ambiguous) return emit('notice', '简写匹配多个穴位，请从候选中选择')
  const n = r.name
  if (!n) return emit('notice', '请先填写腧穴名')
  addRxPoint(n, rxRole.value, rxNote.value.trim())
  rxPoint.value = ''
  rxNote.value = ''
}

const removeRx = (i: number) => props.doc.rx.points.splice(i, 1)

function moveRx(i: number, d: number) {
  const a = props.doc.rx.points
  const j = i + d
  if (j < 0 || j >= a.length) return
  ;[a[i], a[j]] = [a[j], a[i]]
}

/* ---------------- 提示：分区归经 / 配穴建议 / 病机 ---------------- */
const regionHint = computed(() => REGIONS.find((r) => r[0] === props.doc.chief.region))

const pairHints = computed(() => {
  const p = props.doc.diff.primary
  const s = props.doc.diff.secondary
  if (!p) return []
  const out: { text: string; points?: [string, string] }[] = []
  const pairSec = s.find((x) => PAIRS[p] === x)
  if (pairSec) {
    const a = mById(p)?.sp?.['原']
    const b = mById(pairSec)?.sp?.['络']
    if (a && b) out.push({ text: `主客原络：${mShort(p)}原穴 ${a} ＋ ${mShort(pairSec)}络穴 ${b}`, points: [a, b] })
  }
  const same = s.find((x) => SAME[p] === x)
  if (same) out.push({ text: `同名经相接：${mName(p)} ↔ ${mName(same)}，可手足同名经上下同取` })
  return out
})

function setPrimary(id: string) {
  props.doc.diff.primary = props.doc.diff.primary === id ? '' : id
  const i = props.doc.diff.secondary.indexOf(props.doc.diff.primary)
  if (i >= 0) props.doc.diff.secondary.splice(i, 1)
}

function genMech() {
  const tpl = MECH_TPL[props.doc.diff.natures[0]]
  if (!tpl) return emit('notice', '先选一个病性，再生成病机')
  if (!props.doc.diff.primary) return emit('notice', '先选主病经，再生成病机')
  props.doc.diff.mechanism = tpl.replace('{M}', mShort(props.doc.diff.primary))
}

/* ---------------- VAS ---------------- */
const vas = computed(() => {
  const b = props.doc.out.before
  const a = props.doc.out.after
  const d = b - a
  if (!b && !a) return { text: '未评分', cls: 'info' }
  if (d > 0) return { text: `↓ ${d} 分 · ${d >= 4 ? '显效' : '有效'}`, cls: 'ok' }
  if (d === 0) return { text: '持平 · 复查辨证与取穴', cls: 'warn' }
  return { text: `↑ ${-d} 分 · 加重，需复察`, cls: 'danger' }
})
</script>

<template>
  <div ref="scroller" class="form-scroll" @scroll.passive="onScroll">
    <!-- 一 · 定位归经 -->
    <section id="sec1" class="fsec" :class="{ cur: step === 0 }">
      <header>
        <span class="no">一</span>
        <h3>定位归经</h3>
        <small>归经依据①：部位精确到侧面 + 循行路线</small>
      </header>
      <div class="gap">
        <div class="row r3">
          <FieldBox label="姓名">
            <input v-model="doc.meta.name" class="inp" placeholder="患者姓名" @blur="emit('name-blur')" />
          </FieldBox>
          <FieldBox label="性别">
            <select v-model="doc.meta.gender" class="inp">
              <option>女</option>
              <option>男</option>
            </select>
          </FieldBox>
          <FieldBox label="年龄">
            <input v-model="doc.meta.age" class="inp" type="number" min="0" max="120" placeholder="岁" />
          </FieldBox>
        </div>
        <div class="row r3">
          <FieldBox label="职业" hint="与劳损归经相关">
            <input v-model="doc.meta.occupation" class="inp" placeholder="会计 / 司机 / 程序员…" />
          </FieldBox>
          <FieldBox label="就诊日期">
            <input v-model="doc.meta.date" class="inp" type="date" />
          </FieldBox>
          <FieldBox label="诊次">
            <input v-model.number="doc.meta.visit" class="inp" type="number" min="1" max="999" />
          </FieldBox>
        </div>

        <div class="sub danger">禁忌与风险筛查 · 先筛后针</div>
        <p class="tip danger">
          逐项核对针刺安全。勾选风险项后，必须在下方写明<strong>本诊因此作出的调整</strong>（禁针 / 禁灸 /
          禁电针的穴位与刺激量）。此处的勾选与第二节、医案预览自动同步。
        </p>
        <Chips v-model="doc.exam.contra" :options="CONTRA" warm />
        <FieldBox label="因筛查作出的调整">
          <input
            v-model="doc.exam.contraAdjust"
            class="inp"
            placeholder="例：妊娠 → 去合谷、三阴交及腰骶部穴；起搏器 → 禁电针"
          />
        </FieldBox>

        <div class="sub">主诉 · 部位必须写明前 / 后 / 内 / 外侧</div>
        <FieldBox label="主诉">
          <input v-model="doc.chief.text" class="inp" placeholder="如：右小腿外侧疼痛3周（症状＋精确部位＋时间）" />
        </FieldBox>
        <div class="row r3">
          <FieldBox label="症状分区" hint="自动归经提示">
            <select v-model="doc.chief.region" class="inp">
              <option value="">选择分区…</option>
              <option v-for="r in REGIONS" :key="r[0]" :value="r[0]">{{ r[0] }}</option>
            </select>
          </FieldBox>
          <FieldBox label="侧别">
            <select v-model="doc.chief.side" class="inp">
              <option value="">选择…</option>
              <option>左侧</option>
              <option>右侧</option>
              <option>双侧</option>
              <option>中线</option>
            </select>
          </FieldBox>
          <FieldBox label="病程">
            <input v-model="doc.chief.duration" class="inp" placeholder="如：3个月，加重2周" />
          </FieldBox>
        </div>
        <div v-if="regionHint" class="suggest">
          <b>归经提示：</b>{{ regionHint[2] }}
          <div class="schips">
            <button
              v-for="id in regionHint[1]"
              :key="id"
              type="button"
              class="leg"
              :class="{ on: doc.diff.primary === id }"
              @click="setPrimary(id)"
            >
              <i class="dot" :style="{ background: mColor(id) }" />{{ mName(id) }} → 设为主病经
            </button>
          </div>
        </div>

        <div class="sub">现病史与诱因</div>
        <FieldBox label="起病经过">
          <textarea v-model="doc.history.onset" class="inp" rows="2" placeholder="起病时间、缓急、演变过程…" />
        </FieldBox>
        <FieldBox label="诱因">
          <Chips v-model="doc.history.triggers" :options="TRIGGERS" />
        </FieldBox>
        <div class="row r2">
          <FieldBox label="加重因素">
            <input v-model="doc.history.worse" class="inp" placeholder="遇寒 / 遇热 / 活动 / 时辰…" />
          </FieldBox>
          <FieldBox label="缓解因素">
            <input v-model="doc.history.better" class="inp" placeholder="得温 / 喜按 / 休息…" />
          </FieldBox>
        </div>
        <FieldBox label="诊治经过">
          <input v-model="doc.history.prior" class="inp" placeholder="既往针灸 / 理疗 / 用药情况" />
        </FieldBox>

        <div class="sub">异常部位循行描述 · 经脉所过异常部位</div>
        <div class="row r3">
          <FieldBox label="起于">
            <input v-model="doc.trace.from" class="inp" placeholder="如：左腰骶大肠俞处" />
          </FieldBox>
          <FieldBox label="沿行">
            <input v-model="doc.trace.along" class="inp" placeholder="如：臀中、股后、腘窝" />
          </FieldBox>
          <FieldBox label="止于">
            <input v-model="doc.trace.to" class="inp" placeholder="如：外踝后、足跟" />
          </FieldBox>
        </div>
        <FieldBox label="症状性质" hint="性质即病性线索">
          <Chips v-model="doc.trace.qualities" :options="QUALITIES" warm />
        </FieldBox>
        <FieldBox label="伴随症状（按经候问询）">
          <input v-model="doc.trace.other" class="inp" placeholder="如：耳鸣口苦—少阳；鼻塞—阳明；咽干—少阴…" />
        </FieldBox>
      </div>
    </section>

    <!-- 二 · 循经察经 -->
    <section id="sec2" class="fsec" :class="{ cur: step === 1 }">
      <header>
        <span class="no">二</span>
        <h3>经络诊查</h3>
        <small>归经依据②：循扪按切所得阳性反应及其所属经</small>
      </header>
      <div class="gap">
        <div class="builder">
          <FieldBox label="腧穴 / 部位">
            <PointInput v-model="fPoint" placeholder="如：中府（可输 zf / zhongfu）" @submit="addFinding" />
          </FieldBox>
          <FieldBox label="反应类型">
            <Chips v-model="fTypes" :options="F_TYPES" />
          </FieldBox>
          <button type="button" class="btn primary" @click="addFinding">＋ 记录反应</button>
        </div>
        <FieldBox label="备注">
          <input v-model="fNote" class="inp" placeholder="程度、大小、皮温、按压诱发感传等" />
        </FieldBox>

        <div class="listbox">
          <p v-if="!doc.exam.findings.length" class="empty">
            尚未记录察经阳性反应 —— 循、扪、按、切，重点察肘膝以下五输、原、络、郄及背俞募穴。
          </p>
          <div v-for="(f, i) in doc.exam.findings" :key="i" class="item">
            <span class="mbadge" :style="{ background: mColor(f.mer) }">{{ mShort(f.mer) }}</span>
            <div class="grow">
              <b>{{ f.point }}</b>
              <span class="types">：{{ f.types.join('、') }}</span>
              <input v-model="f.note" class="note-inp" placeholder="补充描述（程度、大小、皮温、左右差异…）" />
            </div>
            <span class="ops">
              <button type="button" title="上移" @click="moveFinding(i, -1)">↑</button>
              <button type="button" title="下移" @click="moveFinding(i, 1)">↓</button>
              <button type="button" title="删除" class="del" @click="removeFinding(i)">×</button>
            </span>
          </div>
        </div>

        <FieldBox label="左右对比">
          <select v-model="doc.exam.compare" class="inp">
            <option value="">选择…</option>
            <option>左侧反应显著</option>
            <option>右侧反应显著</option>
            <option>双侧对称</option>
            <option>无明显差异</option>
          </select>
        </FieldBox>

        <div class="sub">全身简况</div>
        <FieldBox label="寒热 / 汗 / 二便 / 睡眠情志">
          <textarea v-model="doc.exam.general" class="inp" rows="2" placeholder="畏寒怕热、汗出、纳寐二便、情志…" />
        </FieldBox>
        <div class="row r2">
          <FieldBox label="舌象"><input v-model="doc.exam.tongue" class="inp" placeholder="舌质舌苔" /></FieldBox>
          <FieldBox label="脉象"><input v-model="doc.exam.pulse" class="inp" placeholder="脉象" /></FieldBox>
        </div>

        <div class="sub">禁忌复核（与第一节自动同步）</div>
        <Chips v-model="doc.exam.contra" :options="CONTRA" warm />
        <p v-if="doc.exam.contra.length" class="warnline">
          ⚠ 已勾选 {{ doc.exam.contra.length }} 项风险：{{ doc.exam.contra.join('、') }}
          <template v-if="!doc.exam.contraAdjust">—— 请在第一节写明本诊调整</template>
        </p>
      </div>
    </section>

    <!-- 三 · 辨经定性 -->
    <section id="sec3" class="fsec" :class="{ cur: step === 2 }">
      <header>
        <span class="no">三</span>
        <h3>辨经</h3>
        <small>何经 · 何层 · 何性 → 病机一句话</small>
      </header>
      <div class="gap">
        <FieldBox label="主病经（单选）">
          <Chips
            :model-value="doc.diff.primary"
            :options="[]"
            :groups="MER_GROUPS"
            :labels="merLabels"
            :dots="merDots"
            single
            @update:model-value="(v) => (doc.diff.primary = v as string)"
          />
        </FieldBox>
        <FieldBox label="受累经（多选）">
          <Chips
            v-model="doc.diff.secondary"
            :options="[]"
            :groups="MER_GROUPS"
            :labels="merLabels"
            :dots="merDots"
          />
        </FieldBox>
        <div class="row r2">
          <FieldBox label="经间关系">
            <select v-model="doc.diff.relation" class="inp">
              <option value="">选择…</option>
              <option>表里经</option>
              <option>同名经</option>
              <option>交会相关</option>
              <option>母子相生</option>
              <option>无明确关联</option>
            </select>
          </FieldBox>
          <FieldBox label="病变层次">
            <select v-model="doc.diff.layer" class="inp">
              <option v-for="l in LAYERS" :key="l" :value="l">{{ l }}</option>
            </select>
          </FieldBox>
        </div>
        <FieldBox label="病性（多选）">
          <Chips v-model="doc.diff.natures" :options="NATURES" warm />
        </FieldBox>
        <FieldBox label="病机一句话" hint="可按所选经与病性自动生成后修改">
          <div class="inline">
            <input v-model="doc.diff.mechanism" class="inp" placeholder="如：寒凝足太阳经，经气痹阻，不通则痛" />
            <button type="button" class="btn" @click="genMech">✦ 生成</button>
          </div>
        </FieldBox>

        <div class="sub">诊断</div>
        <div class="row r2">
          <FieldBox label="中医诊断（病名＋经络证型）">
            <input v-model="doc.dx.tcm" class="inp" placeholder="如：头痛（少阳经头痛·气郁化热）" />
          </FieldBox>
          <FieldBox label="西医参考诊断" hint="供参考与禁忌筛查">
            <input v-model="doc.dx.west" class="inp" placeholder="如：偏头痛（无先兆）" />
          </FieldBox>
        </div>
      </div>
    </section>

    <!-- 四 · 立法选穴 -->
    <section id="sec4" class="fsec" :class="{ cur: step === 3 }">
      <header>
        <span class="no">四</span>
        <h3>选穴</h3>
        <small>治则 → 循经选穴 → 方义必写归经依据</small>
      </header>
      <div class="gap">
        <FieldBox label="治则治法">
          <input v-model="doc.tx.principle" class="inp" placeholder="如：温通足太阳经气，散寒化瘀止痛" />
        </FieldBox>
        <FieldBox label="经典治则（《灵枢·经脉》）">
          <Chips v-model="doc.tx.rules" :options="RULES" />
        </FieldBox>

        <div v-if="pairHints.length" class="suggest">
          <div v-for="(h, i) in pairHints" :key="i" class="pairow">
            <span>💡 {{ h.text }}</span>
            <button
              v-if="h.points"
              type="button"
              class="btn sm"
              @click="(addRxPoint(h.points[0]), addRxPoint(h.points[1]))"
            >
              一键加入处方
            </button>
          </div>
        </div>

        <div class="sub">针灸处方</div>
        <div class="builder">
          <FieldBox label="腧穴">
            <PointInput v-model="rxPoint" placeholder="如：足三里（可输 zsl / zusanli）" @submit="addRxFromInput" />
          </FieldBox>
          <FieldBox label="角色">
            <select v-model="rxRole" class="inp">
              <option>主穴</option>
              <option>配穴</option>
              <option>反应点</option>
            </select>
          </FieldBox>
          <button type="button" class="btn primary" @click="addRxFromInput">＋ 入方</button>
        </div>
        <FieldBox label="方义">
          <input v-model="rxNote" class="inp" placeholder="归经与配穴依据，如：合穴·下合穴，循经远取" />
        </FieldBox>

        <div class="listbox">
          <p v-if="!doc.rx.points.length" class="empty">
            尚未选穴 —— 可在此录入，或到右侧「经络图谱」点穴位 / 点＋直接入方。
          </p>
          <div v-for="(p, i) in doc.rx.points" :key="i" class="item">
            <span class="mbadge" :style="{ background: mColor(p.mer) }">{{ mShort(p.mer) }}</span>
            <div class="grow">
              <b>{{ p.name }}</b>
              <span v-if="p.code && p.code !== 'EX'" class="code">{{ p.code }}</span>
              <span class="role">{{ p.role }}</span>
              <input v-model="p.rationale" class="note-inp" placeholder="方义（归经与配穴依据）" />
            </div>
            <span class="ops">
              <button type="button" title="上移" @click="moveRx(i, -1)">↑</button>
              <button type="button" title="下移" @click="moveRx(i, 1)">↓</button>
              <button type="button" title="删除" class="del" @click="removeRx(i)">×</button>
            </span>
          </div>
        </div>
        <FieldBox label="配穴法（多选）">
          <Chips v-model="doc.rx.combos" :options="COMBOS" />
        </FieldBox>
      </div>
    </section>

    <!-- 五 · 施术方案 -->
    <section id="sec5" class="fsec" :class="{ cur: step === 4 }">
      <header>
        <span class="no">五</span>
        <h3>施术方案</h3>
        <small>迎随补泻 · 留针行针 · 灸量</small>
      </header>
      <div class="gap">
        <FieldBox label="体位">
          <select v-model="doc.op.position" class="inp">
            <option v-for="p in POSITIONS" :key="p" :value="p">{{ p }}</option>
          </select>
        </FieldBox>
        <FieldBox label="补泻手法" hint="顺经为补 · 逆经为泻（迎随）">
          <Chips v-model="doc.op.techniques" :options="TECHS" />
        </FieldBox>
        <div class="row r2">
          <FieldBox label="留针">
            <NumStep v-model="doc.op.retention" :min="0" :max="180" unit="分钟" />
          </FieldBox>
          <FieldBox label="行针">
            <NumStep v-model="doc.op.rounds" :min="0" :max="20" unit="次" />
          </FieldBox>
        </div>
        <div class="row r2">
          <FieldBox label="灸法">
            <select v-model="doc.op.moxa" class="inp">
              <option v-for="m in MOXA" :key="m" :value="m">{{ m }}</option>
            </select>
          </FieldBox>
          <FieldBox label="灸量 / 部位">
            <input v-model="doc.op.moxaDose" class="inp" placeholder="如：肾俞、命门每穴2壮" />
          </FieldBox>
        </div>
        <FieldBox label="灸感">
          <Chips v-model="doc.op.moxaFeel" :options="MOXA_FEEL" />
        </FieldBox>
        <FieldBox label="其他疗法">
          <Chips v-model="doc.op.others" :options="OTHERS" />
        </FieldBox>
        <FieldBox label="参数 / 操作说明">
          <input v-model="doc.op.otherNote" class="inp" placeholder="电针波形频率、放血部位量、拔罐时间等" />
        </FieldBox>
        <FieldBox label="异常情况与处理">
          <input v-model="doc.op.incident" class="inp" placeholder="晕针、滞针、血肿等及处理；无则填「无」" />
        </FieldBox>
      </div>
    </section>

    <!-- 六 · 验效复察 -->
    <section id="sec6" class="fsec" :class="{ cur: step === 5 }">
      <header>
        <span class="no">六</span>
        <h3>验效复察</h3>
        <small>以经统效：症状量化 + 经络阳性反应变化</small>
      </header>
      <div class="gap">
        <div class="sub">疼痛评分 VAS（0–10）</div>
        <div class="vas">
          <span class="k">针前</span>
          <input v-model.number="doc.out.before" type="range" min="0" max="10" />
          <output>{{ doc.out.before }}</output>
        </div>
        <div class="vas">
          <span class="k">针后</span>
          <input v-model.number="doc.out.after" type="range" min="0" max="10" />
          <output>{{ doc.out.after }}</output>
        </div>
        <div class="delta" :class="vas.cls">{{ vas.text }}</div>
        <FieldBox label="经络复察变化">
          <textarea
            v-model="doc.out.examChange"
            class="inp"
            rows="2"
            placeholder="压痛阈值、结节大小硬度、条索张力、皮温、血络色泽的前后对比…"
          />
        </FieldBox>

        <div class="sub">疗程与医嘱</div>
        <div class="row r2">
          <FieldBox label="频次">
            <select v-model="doc.plan.freq" class="inp">
              <option v-for="f in FREQ" :key="f" :value="f">{{ f }}</option>
            </select>
          </FieldBox>
          <FieldBox label="疗程">
            <input v-model="doc.plan.course" class="inp" placeholder="如：10次/疗程" />
          </FieldBox>
        </div>
        <FieldBox label="医嘱">
          <Chips v-model="doc.plan.advice" :options="ADVICE" />
        </FieldBox>
        <FieldBox label="医嘱补充">
          <input v-model="doc.plan.adviceNote" class="inp" placeholder="保暖、姿势、导引锻炼具体方法…" />
        </FieldBox>
        <FieldBox label="下次复诊察经重点">
          <textarea
            v-model="doc.plan.nextFocus"
            class="inp"
            rows="2"
            placeholder="复诊一行式：症状变化 → 再察经 → 辨证修正 → 调穴调法 → 疗效"
          />
        </FieldBox>
        <FieldBox label="医师签名">
          <input v-model="doc.meta.doctor" class="inp" placeholder="签名" />
        </FieldBox>
      </div>
    </section>

    <div class="steps-foot">
      <span v-for="(s, i) in STEPS" :key="s[0]" class="sf" :class="{ on: step === i }" @click="scrollToStep(i)">
        {{ i + 1 }} {{ s[0] }}
      </span>
    </div>
  </div>
</template>

<style scoped>
.form-scroll {
  height: 100%;
  overflow-y: auto;
  padding: 14px 18px 40px;
  scroll-behavior: smooth;
}
.fsec {
  border: 1px solid var(--border);
  border-radius: 8px;
  background: var(--bg);
  margin-bottom: 14px;
  scroll-margin-top: 8px;
}
.fsec.cur {
  border-color: var(--accent);
  box-shadow: 0 0 0 2px color-mix(in srgb, var(--accent) 18%, transparent);
}
.fsec header {
  display: flex;
  align-items: baseline;
  gap: 8px;
  padding: 10px 14px;
  border-bottom: 1px solid var(--border);
  flex-wrap: wrap;
}
.fsec header .no {
  width: 20px;
  height: 20px;
  border-radius: 50%;
  background: var(--accent);
  color: #fff;
  font-size: 11px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex: none;
  align-self: center;
}
.fsec header h3 {
  margin: 0;
  font-size: 14px;
}
.fsec header small {
  font-size: 11px;
  color: var(--text-2);
}
.gap {
  display: flex;
  flex-direction: column;
  gap: 12px;
  padding: 14px;
}
.sub {
  font-size: 11.5px;
  font-weight: 600;
  color: var(--text-2);
  border-left: 3px solid var(--border);
  padding-left: 7px;
  margin-top: 4px;
}
.sub.danger {
  border-left-color: var(--danger);
  color: var(--danger);
}
.tip {
  margin: 0;
  font-size: 11.5px;
  line-height: 1.6;
  color: var(--text-2);
}
.tip.danger {
  background: color-mix(in srgb, var(--danger) 8%, transparent);
  border: 1px solid color-mix(in srgb, var(--danger) 35%, transparent);
  border-radius: 6px;
  padding: 7px 9px;
}
.row {
  display: grid;
  gap: 10px;
}
.r2 {
  grid-template-columns: repeat(2, minmax(0, 1fr));
}
.r3 {
  grid-template-columns: repeat(3, minmax(0, 1fr));
}
.inp {
  width: 100%;
  border: 1px solid var(--border);
  border-radius: 6px;
  background: var(--bg);
  color: var(--text);
  padding: 5px 8px;
  font-size: 13px;
  font-family: inherit;
  line-height: 1.5;
  outline: none;
}
.inp:focus {
  border-color: var(--accent);
}
textarea.inp {
  resize: vertical;
}
.builder {
  display: grid;
  grid-template-columns: minmax(0, 1fr) minmax(0, 1.4fr) auto;
  gap: 10px;
  align-items: end;
}
.inline {
  display: flex;
  gap: 8px;
}
.btn {
  border: 1px solid var(--border);
  background: var(--bg-2);
  color: var(--text);
  border-radius: 6px;
  padding: 5px 11px;
  font-size: 12.5px;
  cursor: pointer;
  white-space: nowrap;
  font-family: inherit;
}
.btn:hover {
  border-color: var(--accent);
}
.btn.primary {
  background: var(--accent);
  border-color: var(--accent);
  color: #fff;
}
.btn.sm {
  padding: 3px 9px;
  font-size: 11.5px;
}
.listbox {
  border: 1px dashed var(--border);
  border-radius: 6px;
  padding: 7px;
  display: flex;
  flex-direction: column;
  gap: 6px;
  min-height: 34px;
}
.listbox .empty {
  margin: 0;
  font-size: 11.5px;
  color: var(--text-2);
  line-height: 1.6;
}
.item {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 4px 6px;
  border-radius: 5px;
  background: var(--bg-2);
}
.mbadge {
  flex: none;
  font-size: 10.5px;
  color: #fff;
  border-radius: 999px;
  padding: 1px 7px;
}
.item .grow {
  flex: 1;
  min-width: 0;
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 12.5px;
}
.item .grow b {
  flex: none;
}
.types,
.code,
.role {
  flex: none;
  font-size: 11px;
  color: var(--text-2);
}
.role {
  border: 1px solid var(--border);
  border-radius: 999px;
  padding: 0 5px;
}
.note-inp {
  flex: 1;
  min-width: 0;
  border: 0;
  border-bottom: 1px dashed var(--border);
  background: transparent;
  color: var(--text);
  font-size: 11.5px;
  padding: 1px 2px;
  outline: none;
  font-family: inherit;
}
.note-inp:focus {
  border-bottom-color: var(--accent);
}
.ops {
  flex: none;
  display: flex;
  gap: 2px;
}
.ops button {
  width: 20px;
  height: 20px;
  border: 1px solid var(--border);
  background: var(--bg);
  color: var(--text-2);
  border-radius: 4px;
  cursor: pointer;
  font-size: 11px;
  line-height: 1;
  padding: 0;
}
.ops button:hover {
  border-color: var(--accent);
  color: var(--text);
}
.ops .del:hover {
  border-color: var(--danger);
  color: var(--danger);
}
.suggest {
  border: 1px solid var(--border);
  border-radius: 6px;
  background: var(--bg-2);
  padding: 8px 10px;
  font-size: 11.5px;
  line-height: 1.6;
  color: var(--text-2);
}
.schips {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
  margin-top: 5px;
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
  font-family: inherit;
}
.leg:hover {
  border-color: var(--accent);
  color: var(--text);
}
.leg.on {
  background: var(--accent);
  border-color: var(--accent);
  color: #fff;
}
.leg .dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  flex: none;
}
.pairow {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  flex-wrap: wrap;
}
.warnline {
  margin: 0;
  font-size: 11.5px;
  color: var(--danger);
  line-height: 1.6;
}
.vas {
  display: flex;
  align-items: center;
  gap: 10px;
}
.vas .k {
  font-size: 12px;
  color: var(--text-2);
  width: 30px;
  flex: none;
}
.vas input {
  flex: 1;
  accent-color: var(--accent);
}
.vas output {
  width: 24px;
  text-align: center;
  font-size: 13px;
  font-variant-numeric: tabular-nums;
}
.delta {
  font-size: 12px;
  font-weight: 600;
}
.delta.info {
  color: var(--text-2);
}
.delta.ok {
  color: #2f855a;
}
.delta.warn {
  color: #b7791f;
}
.delta.danger {
  color: var(--danger);
}
.steps-foot {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  padding: 4px 2px 20px;
}
.sf {
  font-size: 11px;
  color: var(--text-2);
  border: 1px solid var(--border);
  border-radius: 999px;
  padding: 2px 9px;
  cursor: pointer;
}
.sf.on {
  background: var(--accent);
  border-color: var(--accent);
  color: #fff;
}
@media (max-width: 1120px) {
  .r3 {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }
}
</style>
