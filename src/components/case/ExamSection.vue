<script setup lang="ts">
// 二 · 经络诊察（模板第二节）：左侧五法卡（切 / 循推 / 审 / 扪 / 按）+ 极速录入 + 右侧阳性反应记录。
//
// 每张卡片的勾选（特征标签 / 左右）与备注是**待录状态**，点「记录X」才入 `exam.findings`；
// 已选经脉与已选穴位记在 `exam.pick`（模板同口径）。切（脉动点）不选经脉。
import { computed, nextTick, reactive, ref } from 'vue'
import { ACTS, ALL_MER_SELECT, MER_PTS, MER_SELECT, NEG_TAGS, OPT, PT_SIGN, pointMerOf, type Act, type CasePrev } from '../../case/options.ts'
import { mName } from '../../case/data.ts'
import type { CaseDoc, CaseExamPick, CaseFinding, CasePointSel } from '../../case/types.ts'
import { parseQuickFinding } from '../../case/exam-quick.ts'
import { findingText } from '../../case/text.ts'
import PrevFillBtn from './PrevFillBtn.vue'

const props = defineProps<{ doc: CaseDoc; readonly?: boolean; prev?: CasePrev | null; prevDoc?: CaseDoc | null }>()
const emit = defineEmits<{ (e: 'notice', msg: string): void }>()

// 暂隐（用户裁定 2026-12-25）：极速录入快捷条（当前经脉 + 切/循推/审/扪/按）与「左右对比 / 对称性」字段。
// 只隐藏不删代码，恢复把开关改回 true 即可；已存数据里的 exam.compare 照常进正文。
const SHOW_QUICK = false
const SHOW_COMPARE = false

interface CardDef {
  act: Act
  no: string
  title: string
  desc?: string
  mer: boolean
  pt: boolean
  /** [标签, OPT 键] */
  groups: [string, string][]
  note: string
  abd?: boolean
}

const CARDS: CardDef[] = [
  {
    act: '切',
    no: '1',
    title: '切（候）',
    desc: '切候体表脉动点的强弱、深浅、节律；脉盛者为实，脉弱者为虚，实则多热，虚则多寒。',
    mer: false,
    pt: false,
    groups: [
      ['脉动点', 'qie_point'],
      ['深浅', 'qie_depth'],
      ['脉象', 'qie_state'],
    ],
    note: '如：右人迎洪大，左太溪细弱',
  },
  {
    act: '循推',
    no: '2',
    title: '循推（核心）',
    mer: true,
    pt: true,
    groups: [
      ['层次', 'xt_layer'],
      ['形质', 'xt_shape'],
      ['反应', 'xt_reaction'],
    ],
    note: '如：条口至丰隆结块，下巨虚至解溪条索，漏谷至阴陵泉凹陷松软；孔最饱满',
  },
  {
    act: '审',
    no: '3',
    title: '审（视）',
    mer: true,
    pt: true,
    groups: [
      ['部位', 'shen_site'],
      ['络脉', 'shen_vessel'],
      ['皮损', 'shen_skin'],
      ['感觉', 'shen_symptom'],
      ['其他', 'shen_other'],
    ],
    note: '如：双侧小腿前侧巴掌大→整个小腿，红斑、抓痕、结痂；左鱼际浮络色青',
  },
  {
    act: '扪',
    no: '4',
    title: '扪（抚）',
    mer: true,
    pt: true,
    groups: [
      ['部位', 'men_site'],
      ['温度', 'men_temp'],
      ['变化', 'men_dynamic'],
      ['润燥', 'men_moist'],
    ],
    note: '如：双肾俞凉，按之渐温',
  },
  {
    act: '按',
    no: '5',
    title: '按（压 / 弹拨）',
    mer: true,
    pt: true,
    groups: [
      ['按压', 'an_site'],
      ['反应', 'an_react'],
      ['弹拨', 'an_pluck_site'],
      ['指下', 'an_pluck_react'],
    ],
    note: '如：胃脘冷硬，下腹凉而偏硬',
    abd: true,
  },
]

interface ActUI {
  side: string
  tags: string[]
  note: string
}
const blankUI = (): ActUI => ({ side: '', tags: [], note: '' })
const ui = reactive<Record<Act, ActUI>>({
  切: blankUI(),
  循推: blankUI(),
  审: blankUI(),
  扪: blankUI(),
  按: blankUI(),
})

const EMPTY_PICK: CaseExamPick = { mer: '', sel: [] }
function pickOf(act: Act): CaseExamPick {
  if (act === '切') return EMPTY_PICK
  // 兼容缺 exam.pick / 单键残缺（读入清洗过，但本地新对象可能未初始化）
  const exam = props.doc.exam as unknown as { pick?: Record<string, CaseExamPick> }
  if (!exam.pick || typeof exam.pick !== 'object') exam.pick = {}
  const pick = exam.pick as Record<string, CaseExamPick>
  if (!pick[act] || !Array.isArray(pick[act].sel)) pick[act] = { mer: '', sel: [] }
  return pick[act]
}

const curAct = ref<Act>('切')
const globalMer = ref('')
const filterAct = ref('全部')
const flash = ref(-1)
let flashTimer: number | undefined
/** 记住上次用过的经脉/侧别：新开一张卡片、录下一条时自动沿用（切＝脉动点不选经，不记） */
const lastMer = ref('')
const lastSide = ref('')

const cardEls: Partial<Record<Act, HTMLElement | null>> = {}
const noteEls: Partial<Record<Act, HTMLInputElement | null>> = {}
function setCardRef(act: Act, el: unknown) {
  cardEls[act] = (el as HTMLElement | null) || null
}
function setNoteRef(act: Act, el: unknown) {
  noteEls[act] = (el as HTMLInputElement | null) || null
}

function focusAct(act: Act) {
  curAct.value = act
  cardEls[act]?.scrollIntoView({ behavior: 'smooth', block: 'center' })
  window.setTimeout(() => noteEls[act]?.focus(), 260)
}

function onFocusin(act: Act) {
  curAct.value = act
  // 记住上次经脉/侧别：本卡还没选时默认沿用，免得每条都重新点一遍（选错可随时改）
  if (act !== '切' && !pickOf(act).mer && lastMer.value) {
    pickOf(act).mer = lastMer.value
    globalMer.value = lastMer.value
  }
  if (!ui[act].side && lastSide.value) ui[act].side = lastSide.value
}

function onGlobalMerChange(e: Event) {
  const v = (e.target as HTMLSelectElement).value
  globalMer.value = v
  const act = curAct.value
  if (act === '切') {
    globalMer.value = ''
    emit('notice', '「切」按脉动点记录，不选经脉')
    return
  }
  const st = pickOf(act)
  st.mer = v
  st.sel = []
  if (v) lastMer.value = v
  emit('notice', `「${act}」经脉：${v ? mName(v) : '未选'}`)
}

function onCardMer(act: Act, e: Event) {
  const v = (e.target as HTMLSelectElement).value
  const st = pickOf(act)
  st.mer = v
  st.sel = []
  globalMer.value = v
  if (v) lastMer.value = v
}

function toggleTag(act: Act, t: string) {
  const arr = ui[act].tags
  const i = arr.indexOf(t)
  if (i >= 0) arr.splice(i, 1)
  else arr.push(t)
}

function toggleSide(act: Act, v: string) {
  ui[act].side = ui[act].side === v ? '' : v
  if (ui[act].side) lastSide.value = ui[act].side
}

function pointsOfMer(mer: string): string[] {
  return MER_PTS[mer] || []
}

/** 穴位的「指下/反应」选项若已在卡片特征行里以 chip 呈现（如循推的「形质」行），逐穴下拉就是重复的，不再渲染 */
function signInChips(card: CardDef): boolean {
  const key = PT_SIGN[card.act]?.[1]
  return !!key && card.groups.some((g) => g[1] === key)
}

function ptHint(card: CardDef): string {
  const sign = PT_SIGN[card.act][0]
  return signInChips(card)
    ? `点穴位勾选异常；「${sign}」在下方特征行点选。`
    : `点穴位勾选异常；勾选后逐穴选${sign}。`
}

function togglePoint(act: Act, name: string) {
  if (act === '切') return
  const st = pickOf(act)
  const i = st.sel.findIndex((p) => p.name === name)
  if (i >= 0) st.sel.splice(i, 1)
  else st.sel.push({ name, sign: '' })
}

function removeSel(act: Act, i: number) {
  pickOf(act).sel.splice(i, 1)
}

function onSign(pt: CasePointSel, e: Event) {
  pt.sign = (e.target as HTMLSelectElement).value
}

function record(act: Act) {
  const rawTags = ui[act].tags.slice()
  const tags = rawTags.filter((v) => NEG_TAGS.indexOf(v) < 0)
  const note = ui[act].note.trim()
  const pts = act === '切' ? [] : pickOf(act).sel.map((p) => ({ name: p.name, sign: p.sign || '' }))
  if (!tags.length && !note && !pts.length) {
    emit('notice', rawTags.length ? '「无」表示该项无异常，不记入阳性记录' : '请先点选特征、穴位或输入描述')
    return
  }
  const mer = act === '切' ? '' : pickOf(act).mer
  const side = ui[act].side
  const f: CaseFinding = { act, mer, side, tags, note, points: pts, linked: false }
  props.doc.exam.findings.push(f)
  flash.value = props.doc.exam.findings.length - 1
  if (flashTimer) window.clearTimeout(flashTimer)
  flashTimer = window.setTimeout(() => (flash.value = -1), 1300)
  ui[act].tags = []
  ui[act].note = ''
  // 侧别不清空：录下一条同侧反应时沿用（跨侧时点另一侧即可）
  if (act !== '切') pickOf(act).sel = []
  emit('notice', `已记：${act}${mer ? ' · ' + mName(mer) : ''}${pts.length ? ' · ' + pts.length + ' 穴' : ''}`)
  nextTick(() => noteEls[act]?.focus())
}

function removeFinding(i: number) {
  props.doc.exam.findings.splice(i, 1)
}

/* ---------------- 一行快录：「穴名 反应 备注」回车即入点+标反应+补经脉 ---------------- */
const qk = reactive<Record<Act, string>>({ 切: '', 循推: '', 审: '', 扪: '', 按: '' })
function quickAdd(act: Act) {
  if (props.readonly || act === '切') return
  const raw = qk[act].trim()
  if (!raw) return
  const st = pickOf(act)
  const parsed = parseQuickFinding(raw, act)
  const { points: addedPts, signs, texts } = parsed
  if (!addedPts.length && !signs.length && !texts.length) return
  for (const name of addedPts) {
    if (!st.sel.some((p) => p.name === name)) st.sel.push({ name, sign: '' })
  }
  // 没选经脉：按第一个穴所属经脉自动补上（常一路沿同一经，省一次下拉）
  if (addedPts.length && !st.mer) {
    const mer = pointMerOf(addedPts[0])
    if (mer && mer !== 'EX') {
      st.mer = mer
      globalMer.value = mer
      lastMer.value = mer
    }
  }
  for (const s of signs) if (!ui[act].tags.includes(s)) ui[act].tags.push(s)
  if (texts.length) ui[act].note = [ui[act].note.trim(), texts.join(' ')].filter(Boolean).join(' ')
  qk[act] = ''
  const seg: string[] = []
  if (addedPts.length) seg.push(addedPts.join('、'))
  if (signs.length) seg.push(signs.join(' '))
  if (texts.length) seg.push(texts.join(' '))
  emit('notice', `快录：${seg.join(' · ')}（确认后回车即记）`)
}

/* ---------------- 记变化：复诊沿用上诊察经（逐条沿用 / 全部沿用） ---------------- */
const prevFindings = computed(() => {
  if (!props.prevDoc) return []
  return props.prevDoc.exam.findings.map((f, i) => ({ i, f, text: findingText(props.prevDoc!, i) }))
})
function sameFinding(a: CaseFinding, b: CaseFinding): boolean {
  return (
    a.act === b.act &&
    a.mer === b.mer &&
    a.side === b.side &&
    a.note === b.note &&
    a.linked === b.linked &&
    JSON.stringify(a.tags) === JSON.stringify(b.tags) &&
    JSON.stringify(a.points) === JSON.stringify(b.points)
  )
}
function prevReused(i: number): boolean {
  const p = props.prevDoc?.exam.findings[i]
  return !!p && props.doc.exam.findings.some((f) => sameFinding(f, p))
}
function reuseFinding(i: number) {
  if (props.readonly) return
  const p = props.prevDoc?.exam.findings[i]
  if (!p) return
  if (prevReused(i)) return emit('notice', '此条已在本诊阳性记录中')
  props.doc.exam.findings.push({
    act: p.act,
    mer: p.mer,
    side: p.side,
    tags: p.tags.slice(),
    note: p.note,
    points: p.points.map((x) => ({ ...x })),
    linked: p.linked,
  })
  flash.value = props.doc.exam.findings.length - 1
  if (flashTimer) window.clearTimeout(flashTimer)
  flashTimer = window.setTimeout(() => (flash.value = -1), 1300)
  emit('notice', `已沿用上诊：${p.act}${p.mer ? ' · ' + mName(p.mer) : ''}（有变化在右侧直接改或删除重记）`)
}

const fcount = computed(() => `${props.doc.exam.findings.length} 条`)
const filtered = computed(() =>
  props.doc.exam.findings
    .map((f, i) => ({ f, i }))
    .filter((x) => filterAct.value === '全部' || x.f.act === filterAct.value),
)
</script>

<template>
  <section id="sec2" class="sec">
    <header>
      <span class="no">二</span>
      <h2>经络诊察</h2>
      <span class="grow" />
      <PrevFillBtn
        :doc="doc"
        :prev-doc="prevDoc"
        :paths="['exam.findings']"
        :disabled="readonly"
        @notice="emit('notice', $event)"
      />
    </header>
    <div class="body bg-s2">
      <div class="upstroke">
        <b>上诊阳性</b>
        <span class="v">{{ prev?.findingsText || '—' }}</span>
        <span class="grow" />
        <span style="font-size: 10.5px">只作参照 · 变化本身才是本诊依据</span>
      </div>

      <div v-if="!readonly && prevFindings.length" class="prevsame">
        <div class="ps-head">记变化 · 上诊 {{ prevFindings.length }} 条：逐条点「沿用此条」照搬进本诊（不沿用＝本次已消）；沿用后可在右侧直接改经脉/备注或删除</div>
        <div v-for="pf in prevFindings" :key="pf.i" class="ps-row">
          <span class="ps-t">{{ pf.text }}</span>
          <button
            type="button"
            class="btn sm"
            :disabled="readonly || prevReused(pf.i)"
            :title="prevReused(pf.i) ? '本诊已有相同记录' : '把这条照搬进本诊阳性记录'"
            @click="reuseFinding(pf.i)"
          >
            {{ prevReused(pf.i) ? '✓ 已沿用' : '沿用此条' }}
          </button>
        </div>
      </div>

      <div v-if="SHOW_QUICK" class="qbar">
        <b>极速录入</b>
        <label class="inline" style="gap: 3px">
          当前经脉
          <select class="inp" style="width: 148px" :value="globalMer" :disabled="readonly" @change="onGlobalMerChange">
            <option value="">经脉…</option>
            <option v-for="m in MER_SELECT" :key="m.id" :value="m.id">{{ m.name }}</option>
          </select>
        </label>
        <button
          v-for="a in ACTS"
          :key="a"
          type="button"
          class="key"
          :disabled="readonly"
          @click="focusAct(a)"
        >
          {{ a }}
        </button>
        <span class="grow" />
        <span class="status">点选特征 → 输入备注 → 回车即记</span>
      </div>

      <label v-if="SHOW_COMPARE" class="f">
        <span>左右对比 / 对称性</span>
        <input
          v-model="doc.exam.compare"
          class="inp"
          :disabled="readonly"
          placeholder="如：双侧对称；右侧重于左侧；左轻右重"
        />
      </label>

      <div class="exam-grid">
        <div class="exam-left">
          <article
            v-for="card in CARDS"
            :key="card.act"
            :ref="(el) => setCardRef(card.act, el)"
            class="act"
            :data-act="card.act"
            @focusin="onFocusin(card.act)"
          >
            <header>
              <span class="n">{{ card.no }}</span>
              <h3>{{ card.title }}</h3>
              <small v-if="card.desc">{{ card.desc }}</small>
            </header>

            <div class="aline">
              <label v-if="card.mer">经脉</label>
              <select
                v-if="card.mer"
                class="inp mer-sel"
                :value="pickOf(card.act).mer"
                :disabled="readonly"
                @change="onCardMer(card.act, $event)"
              >
                <option value="">经脉…</option>
                <option v-for="m in MER_SELECT" :key="m.id" :value="m.id">{{ m.name }}</option>
              </select>
              <label v-if="!card.mer">左右</label>
              <label v-else style="width: auto">左右</label>
              <div class="chips">
                <button
                  v-for="v in OPT.side"
                  :key="v"
                  type="button"
                  class="chip"
                  :class="{ on: ui[card.act].side === v }"
                  :disabled="readonly"
                  @click="toggleSide(card.act, v)"
                >
                  {{ v }}
                </button>
              </div>
            </div>

            <!-- 循推 / 审 / 扪 / 按：选经后列出该经穴位 -->
            <div v-if="card.pt" class="ptbox">
              <template v-if="!pickOf(card.act).mer">
                <p class="hint">选定经脉后，这里列出该经穴位；可直接点选异常穴位。</p>
              </template>
              <template v-else>
                <div class="aline">
                  <label>穴位</label>
                  <div class="chips ptchips">
                    <button
                      v-for="n in pointsOfMer(pickOf(card.act).mer)"
                      :key="n"
                      type="button"
                      class="chip tiny"
                      :class="{ on: pickOf(card.act).sel.some((p) => p.name === n) }"
                      :disabled="readonly"
                      @click="togglePoint(card.act, n)"
                    >
                      {{ n }}
                    </button>
                  </div>
                </div>
                <div v-if="pickOf(card.act).sel.length" class="ptlist">
                  <div v-for="(pt, i) in pickOf(card.act).sel" :key="pt.name" class="ptrow">
                    <span class="pn">{{ pt.name }}</span>
                    <select v-if="!signInChips(card)" :value="pt.sign" :disabled="readonly" @change="onSign(pt, $event)">
                      <option value="">{{ PT_SIGN[card.act][0] }}…</option>
                      <option v-for="v in OPT[PT_SIGN[card.act][1]]" :key="v" :value="v">{{ v }}</option>
                    </select>
                    <button type="button" class="del" title="移除" :disabled="readonly" @click="removeSel(card.act, i)">×</button>
                  </div>
                </div>
                <p v-else class="hint">{{ ptHint(card) }}</p>
              </template>
              <!-- 快录框常驻：未选经脉时也能用（快录首个穴自动补经脉/记住上次经脉） -->
              <div class="inline qkrow">
                <input
                  v-model="qk[card.act]"
                  class="inp"
                  :disabled="readonly"
                  placeholder="快录：穴名 反应 备注，如「外关 压痛」回车"
                  @keydown.enter.prevent="quickAdd(card.act)"
                />
                <button type="button" class="btn sm" :disabled="readonly" @click="quickAdd(card.act)">快录</button>
              </div>
            </div>

            <div v-for="g in card.groups" :key="g[0]" class="aline">
              <label>{{ g[0] }}</label>
              <div class="chips">
                <button
                  v-for="v in OPT[g[1]]"
                  :key="v"
                  type="button"
                  class="chip"
                  :class="{ on: ui[card.act].tags.includes(v) }"
                  :disabled="readonly"
                  @click="toggleTag(card.act, v)"
                >
                  {{ v }}
                </button>
              </div>
            </div>

            <template v-if="card.abd">
              <div class="sub">腹诊</div>
              <div class="aline">
                <label>腹诊</label>
                <div class="chips">
                  <button
                    v-for="v in OPT.abd_sign"
                    :key="v"
                    type="button"
                    class="chip"
                    :class="{ on: ui[card.act].tags.includes(v) }"
                    :disabled="readonly"
                    @click="toggleTag(card.act, v)"
                  >
                    {{ v }}
                  </button>
                </div>
              </div>
            </template>

            <div class="inline">
              <input
                :ref="(el) => setNoteRef(card.act, el)"
                v-model="ui[card.act].note"
                class="inp"
                :disabled="readonly"
                :placeholder="card.note"
                @keydown.enter.prevent="record(card.act)"
              />
              <button type="button" class="btn primary" :disabled="readonly" @click="record(card.act)">
                记录{{ card.act }}
              </button>
            </div>
          </article>
        </div>

        <!-- 右侧：阳性反应记录 -->
        <aside class="exam-side">
          <div class="sub core">
            <span>阳性反应记录（按切、循推、审、扪、按顺序排列）</span><span class="fcount">{{ fcount }}</span>
          </div>
          <div class="filter">
            <button
              v-for="a in ['全部', ...ACTS]"
              :key="a"
              type="button"
              :class="{ on: filterAct === a }"
              @click="filterAct = a"
            >
              {{ a }}
            </button>
          </div>
          <div class="list">
            <p v-if="!filtered.length" class="empty">尚未记录阳性反应。点手法卡的特征，回车即记。</p>
            <div v-for="x in filtered" :key="x.i" class="finding" :class="{ new: flash === x.i }">
              <div class="fhead">
                <span class="ab" :class="x.f.act">{{ x.f.act }}</span>
                <span v-if="x.f.act === '切'" class="nosel">按脉动点记录</span>
                <select v-else v-model="x.f.mer" class="fmer" :disabled="readonly">
                  <option value="">经脉…</option>
                  <option v-for="m in ALL_MER_SELECT" :key="m.id" :value="m.id">{{ m.name }}</option>
                </select>
                <label class="link" title="勾选表示该条反应与本次主症相关，供辨经时与主症症候对接">
                  <input v-model="x.f.linked" type="checkbox" :disabled="readonly" />主症
                </label>
                <span class="ops">
                  <button type="button" title="删除本条" :disabled="readonly" @click="removeFinding(x.i)">×</button>
                </span>
              </div>
              <div class="fbody">
                <div class="ftags">
                  <i v-for="t in x.f.tags" :key="'t' + t">{{ t }}</i>
                  <i v-if="x.f.side">{{ x.f.side }}</i>
                  <i v-for="p in x.f.points" :key="'p' + p.name" class="pt">
                    {{ p.name }}{{ p.sign ? '·' + p.sign : '' }}
                  </i>
                </div>
                <input
                  v-model="x.f.note"
                  class="fnote"
                  :disabled="readonly"
                  placeholder="补充描述：程度、大小、左右差异…"
                />
              </div>
            </div>
          </div>
        </aside>
      </div>
    </div>
  </section>
</template>

<style scoped>
.sec {
  border: 1px solid var(--border);
  border-radius: 8px;
  margin-bottom: 14px;
  background: var(--bg);
  scroll-margin-top: 10px;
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
.sec > header .grow {
  flex: 1;
  min-width: 8px;
}
.body {
  padding: 12px 14px;
  display: flex;
  flex-direction: column;
  gap: 11px;
  border-radius: 0 0 8px 8px;
}
.bg-s2 {
  background: #e8f1fa;
}
@media (prefers-color-scheme: dark) {
  .bg-s2 {
    background: color-mix(in srgb, #3f7cbf 12%, var(--bg));
  }
}
.hint {
  margin: 0;
  font-size: 11px;
  color: var(--text-2);
  line-height: 1.6;
}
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
.sub {
  font-size: 11.5px;
  font-weight: 600;
  color: var(--text-2);
  border-left: 3px solid var(--border);
  padding-left: 7px;
}
.sub.core {
  border-left-color: var(--gold, #8f6f1e);
  color: var(--gold, #8f6f1e);
}
.chips {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
}
.chip {
  border: 1px solid var(--border);
  background: var(--bg);
  color: var(--text-2);
  border-radius: 999px;
  padding: 6px 11px;
  min-height: 32px;
  font-size: 12px;
  line-height: 1.2;
  cursor: pointer;
  font-family: inherit;
}
.chip.tiny {
  padding: 4px 9px;
  min-height: 26px;
  font-size: 11px;
}
.chip:hover {
  border-color: var(--accent);
  color: var(--text);
}
.chip.on {
  background: var(--accent);
  border-color: var(--accent);
  color: #fff;
  font-weight: 600;
}
.chip:disabled {
  cursor: default;
  opacity: 0.7;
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
  width: 38px;
}
.aline .chips {
  flex: 1;
  min-width: 0;
}
.aline select {
  flex: none;
  width: 132px;
}
.mer-sel {
  flex: none;
  width: 132px;
  min-height: 32px;
  padding: 3px 6px;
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
.qbar {
  display: flex;
  align-items: center;
  gap: 7px;
  flex-wrap: wrap;
  padding: 8px 10px;
  border: 1px solid var(--border);
  border-radius: 7px;
  background: var(--bg-2);
}
.qbar b {
  font-size: 12px;
}
.qbar .key {
  border: 1px solid var(--accent);
  background: var(--bg);
  color: var(--accent);
  border-radius: 6px;
  padding: 6px 12px;
  min-height: 32px;
  font-weight: 600;
  cursor: pointer;
  font-family: inherit;
}
.qbar .key:hover {
  background: var(--accent);
  color: #fff;
}
.qbar .grow {
  flex: 1;
  min-width: 8px;
}
.qbar .status {
  font-size: 11px;
  color: var(--text-2);
}
.inline {
  display: flex;
  gap: 6px;
  align-items: center;
  flex-wrap: wrap;
}
.inline .inp {
  flex: 1;
  min-width: 120px;
}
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
}
.exam-side .sub.core span:first-child {
  min-width: 0;
}
.sub.core .prev-fill, .f > span .prev-fill {
  margin-left: 6px;
  vertical-align: middle;
}
.fcount {
  font-size: 11px;
  font-weight: 400;
  color: var(--text-2);
  flex: none;
  white-space: nowrap;
}
.act {
  border: 1px solid var(--border);
  border-left: 4px solid var(--gold, #8f6f1e);
  border-radius: 7px;
  padding: 10px 11px;
  display: flex;
  flex-direction: column;
  gap: 8px;
  background: var(--bg);
}
.act[data-act='循推'] {
  border-left-color: var(--accent);
  background: color-mix(in srgb, var(--accent) 3%, var(--bg));
}
.act[data-act='切'] {
  border-left-color: #2f855a;
}
.act[data-act='扪'] {
  border-left-color: #b7791f;
}
.act[data-act='按'] {
  border-left-color: var(--danger);
}
.act > header {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}
.act > header .n {
  width: 22px;
  height: 22px;
  border-radius: 50%;
  background: var(--gold, #8f6f1e);
  color: #fff;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  font-size: 11px;
  flex: none;
}
.act[data-act='循推'] > header .n {
  background: var(--accent);
}
.act[data-act='切'] > header .n {
  background: #2f855a;
}
.act[data-act='扪'] > header .n {
  background: #b7791f;
}
.act[data-act='按'] > header .n {
  background: var(--danger);
}
.act > header h3 {
  margin: 0;
  font-size: 13px;
}
.act > header small {
  font-size: 11px;
  color: var(--text-2);
  flex: 1;
  min-width: 180px;
}
.ptbox {
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.ptlist {
  display: flex;
  flex-direction: column;
  gap: 4px;
  border-left: 2px solid var(--gold, #8f6f1e);
  padding-left: 7px;
}
.ptrow {
  display: flex;
  align-items: center;
  gap: 6px;
}
.ptrow .pn {
  font-size: 12px;
  min-width: 62px;
  white-space: nowrap;
}
.ptrow select {
  flex: 0 1 210px;
  min-width: 120px;
  padding: 3px 6px;
  border: 1px solid var(--border);
  border-radius: 4px;
  background: var(--bg);
  color: var(--text);
  font-size: 11.5px;
  min-height: 28px;
  font-family: inherit;
}
.ptrow .del {
  border: 1px solid var(--border);
  background: var(--bg);
  color: var(--danger);
  border-radius: 4px;
  width: 24px;
  height: 24px;
  line-height: 1;
  padding: 0;
  font-size: 12px;
  flex: none;
  cursor: pointer;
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
.btn.primary {
  background: var(--accent);
  border-color: var(--accent);
  color: #fff;
}
.filter {
  display: flex;
  gap: 4px;
  flex-wrap: wrap;
}
.filter button {
  border: 1px solid var(--border);
  background: var(--bg);
  color: var(--text-2);
  border-radius: 999px;
  padding: 3px 10px;
  font-size: 11px;
  cursor: pointer;
  font-family: inherit;
}
.filter button.on {
  background: var(--accent);
  border-color: var(--accent);
  color: #fff;
}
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
  padding: 5px 2px;
}
.finding {
  display: flex;
  flex-direction: column;
  align-items: stretch;
  gap: 4px;
  padding: 6px 7px;
  border-radius: 5px;
  background: var(--bg-2);
}
.finding.new {
  animation: flashRow 1.3s ease-out;
}
@keyframes flashRow {
  0% {
    background: color-mix(in srgb, var(--accent) 22%, var(--bg-2));
    box-shadow: 0 0 0 2px color-mix(in srgb, var(--accent) 28%, transparent);
  }
  100% {
    background: var(--bg-2);
    box-shadow: none;
  }
}
.fhead {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
}
.ab {
  flex: none;
  font-size: 11px;
  color: #fff;
  background: var(--gold, #8f6f1e);
  border-radius: 4px;
  padding: 1px 7px;
  white-space: nowrap;
}
.ab.循推 {
  background: var(--accent);
}
.ab.切 {
  background: #2f855a;
}
.ab.扪 {
  background: #b7791f;
}
.ab.按 {
  background: var(--danger);
}
.fhead .fmer {
  flex: 1;
  min-width: 0;
  width: auto;
  padding: 3px 5px;
  border: 1px solid var(--border);
  border-radius: 4px;
  background: var(--bg);
  color: var(--text);
  font-size: 11.5px;
  font-family: inherit;
}
.fhead .nosel {
  font-size: 11px;
  color: var(--text-2);
  flex: 1;
  min-width: 0;
}
.link {
  font-size: 11px;
  color: var(--text-2);
  white-space: nowrap;
  display: flex;
  align-items: center;
  gap: 3px;
  margin-left: auto;
}
.ops {
  display: flex;
  gap: 2px;
  flex: none;
}
.ops button {
  border: 1px solid var(--border);
  background: var(--bg);
  color: var(--text-2);
  border-radius: 4px;
  width: 22px;
  height: 22px;
  line-height: 1;
  padding: 0;
  font-size: 11px;
  cursor: pointer;
}
.ops button:hover {
  border-color: var(--accent);
}
.fbody {
  width: 100%;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.ftags {
  font-size: 11px;
  color: var(--text-2);
  line-height: 1.4;
}
.ftags i {
  font-style: normal;
  color: var(--accent);
  margin-right: 6px;
}
.ftags i.pt {
  color: var(--gold, #8f6f1e);
}
.fnote {
  border: 0;
  border-bottom: 1px dashed var(--border);
  background: transparent;
  color: var(--text);
  padding: 2px;
  outline: none;
  width: 100%;
  font-size: 12px;
  font-family: inherit;
}
.fnote:focus {
  border-bottom-color: var(--accent);
}
.prevsame {
  border: 1px dashed var(--border);
  border-radius: 6px;
  padding: 6px 9px;
  background: var(--bg);
  display: flex;
  flex-direction: column;
  gap: 4px;
}
.ps-head {
  font-size: 10.5px;
  color: var(--text-2);
}
.ps-row {
  display: flex;
  align-items: center;
  gap: 8px;
}
.ps-t {
  flex: 1;
  min-width: 0;
  font-size: 11.5px;
  color: var(--text);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.qkrow {
  margin-top: 4px;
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
</style>
