<script setup lang="ts">
// 三 · 辨经（模板第三节）：主症症候结构 / 异常经脉筛查 / 对接与旁证 / 辨经结论，
// 右侧「辨经汇总」逐条异常经脉聚合诊察依据、对接旁证与定性角色（只读）。
import { computed, reactive, ref } from 'vue'
import {
  ALL_MER_SELECT,
  MER12_DOTS,
  MER12_IDS,
  MER12_LABELS,
  MER_DOTS,
  MER_IDS,
  MER_LABELS,
  OPT,
  symptomPoolOf,
  type CasePrev,
} from '../../case/options.ts'
import { mColor, mName } from '../../case/data.ts'
import type { CaseDoc } from '../../case/types.ts'
import Chips from './Chips.vue'
import PrevFillBtn from './PrevFillBtn.vue'

const props = defineProps<{ doc: CaseDoc; readonly?: boolean; prev?: CasePrev | null; prevDoc?: CaseDoc | null }>()
const emit = defineEmits<{ (e: 'notice', msg: string): void; (e: 'prev-action', kind: 'mech' | 'mer'): void }>()

function setPrimary(v: string | string[]) {
  props.doc.diff.primary = v as string
}
function setResult(v: string | string[]) {
  props.doc.diff.result = v as string
}
function setRelation(v: string | string[]) {
  props.doc.diff.relation = v as string
}

/* ---------------- 异常经脉提示 / 取诊察经脉 ---------------- */
const examMers = computed(() => {
  const out: string[] = []
  for (const f of props.doc.exam.findings) {
    if (f.mer && !out.includes(f.mer)) out.push(f.mer)
  }
  return out
})

const abnHint = computed(() =>
  examMers.value.length
    ? `第二节诊察到的经脉：${examMers.value.map(mName).join('、')}。点「取本节诊察经脉」可一键勾选；未列出的可直接在上一行勾选。`
    : '第二节尚未记录经脉；可在上一行直接勾选，或先回第二节录入。',
)

function pullExamMers() {
  if (!examMers.value.length) {
    emit('notice', '第二节还没有带经脉的记录')
    return
  }
  const merged = props.doc.diff.abn.slice()
  examMers.value.forEach((m) => {
    if (!merged.includes(m)) merged.push(m)
  })
  props.doc.diff.abn = merged
  emit('notice', `已取 ${examMers.value.length} 条经脉`)
}

/* ---------------- 对接与旁证 ---------------- */
const mapSym = reactive({ v: '' })
const mapMer = reactive({ v: '' })
const mapProof = reactive({ v: '' })
const mapSymInput = ref<HTMLInputElement | null>(null)

/** 症状候选池：与验效复察「评分指标」共用 symptomPoolOf；只供点选，不自动写结论 */
const symCandidates = computed(() => symptomPoolOf(props.doc))

function pickSym(s: string) {
  if (props.readonly) return
  mapSym.v = s
  mapSymInput.value?.focus()
}

function addMap() {
  const sym = mapSym.v.trim()
  // 新增行默认沿用上一行的经脉与旁证；下拉里已显式改过则以显式值为准
  const last = props.doc.diff.map[props.doc.diff.map.length - 1]
  const mer = mapMer.v || (last ? last.mer : '')
  const proof = mapProof.v || (last ? last.proof : '')
  if (!sym && !mer) {
    emit('notice', '请填症候或选经脉')
    return
  }
  props.doc.diff.map.push({ sym, mer, proof })
  mapSym.v = ''
  // 第一行录完后保持下拉现值，让连续录入直接沿用；首行仍为空
  emit('notice', `已记对接：${sym || mName(mer)}`)
}

function removeMap(i: number) {
  props.doc.diff.map.splice(i, 1)
}

const mapGap = computed(() => {
  const abn = props.doc.diff.abn.filter(Boolean)
  const rows = props.doc.diff.map
  const used = new Set(rows.map((r) => r.mer).filter(Boolean))
  const gap = abn.filter((m) => !used.has(m))
  const noProof = rows.filter((r) => (r.sym || r.mer) && !r.proof).length
  const parts: string[] = []
  if (!abn.length) parts.push('第二节尚未取到异常经脉，可先在第二节记录，再点「取本节诊察经脉」。')
  else if (gap.length) parts.push('尚未对接的异常经脉：' + gap.map(mName).join('、'))
  else parts.push('异常经脉已全部对接。')
  if (noProof) parts.push('另有 ' + noProof + ' 条记录缺旁证。')
  return parts.join(' ')
})

/* ---------------- 辨经汇总（右侧） ---------------- */
const abnList = computed(() => props.doc.diff.abn.filter(Boolean))
const diffCount = computed(() => `${abnList.value.length} 经`)

const diffCards = computed(() =>
  abnList.value.map((m) => {
    const fis = props.doc.exam.findings.filter((f) => f.mer === m)
    const maps = props.doc.diff.map.filter((r) => r.mer === m)
    const isPri = props.doc.diff.primary === m
    const isSec = props.doc.diff.secondary.includes(m)
    const acts: string[] = []
    fis.forEach((f) => {
      if (f.act && !acts.includes(f.act)) acts.push(f.act)
    })
    const sides: string[] = []
    fis.forEach((f) => {
      if (f.side && !sides.includes(f.side)) sides.push(f.side)
    })
    const proofs: string[] = []
    maps.forEach((r) => {
      if (r.proof && !proofs.includes(r.proof)) proofs.push(r.proof)
    })
    const syms = maps.map((r) => r.sym).filter(Boolean)
    return {
      m,
      name: mName(m),
      color: mColor(m),
      pri: isPri,
      role: isPri ? '主病经' : isSec ? '受累经' : '未定性',
      n: fis.length,
      acts,
      sides: sides.join('·'),
      linked: fis.filter((f) => f.linked).length,
      mapsLen: maps.length,
      syms,
      proofs,
    }
  }),
)

const diffGap = computed(() => {
  if (!abnList.value.length) return ''
  const rows = props.doc.diff.map
  const used = new Set(rows.map((r) => r.mer).filter(Boolean))
  const noLink = abnList.value.filter((m) => !used.has(m))
  let msg = noLink.length
    ? '尚未对接的异常经脉：' + noLink.map(mName).join('、')
    : '各异常经脉均已建立对接记录。'
  if (props.doc.diff.primary && !abnList.value.includes(props.doc.diff.primary)) {
    msg += `；主病经 ${mName(props.doc.diff.primary)} 不在异常经脉清单中，请核对。`
  }
  return msg
})
</script>

<template>
  <section id="sec3" class="sec">
    <header>
      <span class="no">三</span>
      <h2>辨经</h2>
    </header>
    <div class="body bg-s3">
      <div class="exam-grid">
        <div class="exam-left">
          <!-- 1 主症及其症候结构 -->
          <article class="blk">
            <header>
              <span class="n">1</span>
              <h3>主症及其症候结构</h3><PrevFillBtn :doc="doc" :prev-doc="prevDoc" :paths="['diff.struct', 'diff.site', 'diff.prop', 'diff.course', 'diff.other', 'diff.chronic']" :disabled="readonly" @notice="emit('notice', $event)" />
              <small>辨经从确定症候结构开始：病位、病性、病程三项定性，再看症与症的关联</small>
            </header>
            <label class="f">
              <span>症候结构（一句话）</span>
              <input
                v-model="doc.diff.struct"
                class="inp"
                :disabled="readonly"
                placeholder="如：胃脘胀满，食后加重，伴吞酸、便溏，苔白厚，脉沉弦"
              />
            </label>
            <div class="aline">
              <label>病位</label>
              <Chips :disabled="readonly" v-model="doc.diff.site" :options="OPT.dx_site" />
            </div>
            <div class="aline">
              <label>病性</label>
              <Chips :disabled="readonly" v-model="doc.diff.prop" :options="OPT.dx_prop" />
            </div>
            <div class="aline">
              <label>病程</label>
              <Chips :disabled="readonly" v-model="doc.diff.course" :options="OPT.dx_course" />
            </div>
            <div class="row r2">
              <label class="f">
                <span>兼症（与主症同因并列 / 先后因果）</span>
                <input v-model="doc.diff.other" class="inp" :disabled="readonly" placeholder="如：吞酸、便溏、矢气频" />
              </label>
              <label class="f">
                <span>宿疾 / 并存无关症候</span>
                <input
                  v-model="doc.diff.chronic"
                  class="inp"
                  :disabled="readonly"
                  placeholder="如：腰椎间盘突出多年，另有慢性皮炎"
                />
              </label>
            </div>
          </article>

          <!-- 2 异常经脉筛查 -->
          <article class="blk">
            <header>
              <span class="n">2</span>
              <h3>异常经脉筛查</h3><PrevFillBtn :doc="doc" :prev-doc="prevDoc" :paths="['diff.abn', 'diff.judge']" :disabled="readonly" @notice="emit('notice', $event)" />
              <small>诊察常发现多条经脉异常，须挑出「异常明显 + 与主症关系密切」者</small>
              <button type="button" class="btn sm" :disabled="readonly" @click="pullExamMers">取本节诊察经脉</button>
            </header>
            <div class="aline">
              <label>异常经脉</label>
              <Chips :disabled="readonly" v-model="doc.diff.abn" :options="MER_IDS" :labels="MER_LABELS" :dots="MER_DOTS" />
            </div>
            <div class="aline">
              <label>判定</label>
              <Chips :disabled="readonly" v-model="doc.diff.judge" :options="OPT.abn_judge" />
            </div>
            <p class="hint">{{ abnHint }}</p>
          </article>

          <!-- 3 对接与旁证 -->
          <article class="blk">
            <header>
              <span class="n">3</span>
              <h3>对接与旁证</h3><PrevFillBtn :doc="doc" :prev-doc="prevDoc" :paths="['diff.dir', 'diff.map', 'diff.result']" :disabled="readonly" @notice="emit('notice', $event)" />
              <small>对接要双向：从经脉找症候、从症候找经脉；逐条记「症候 ↔ 异常经脉 ↔ 旁证」</small>
            </header>
            <div class="aline">
              <label>方向</label>
              <Chips :disabled="readonly" v-model="doc.diff.dir" :options="OPT.map_dir" />
            </div>
            <div class="sub core">
              <span>对接总表</span><span class="fcount">{{ doc.diff.map.length }} 条</span>
            </div>
            <div class="inline">
              <input
                ref="mapSymInput"
                v-model="mapSym.v"
                class="inp"
                :disabled="readonly"
                placeholder="症候，如：胃脘胀满（点下方候选或直接输入自定义）"
                @keydown.enter.prevent="addMap"
              />
              <select v-model="mapMer.v" class="inp" style="flex: 0 0 170px" :disabled="readonly">
                <option value="">经脉…</option>
                <option v-for="m in ALL_MER_SELECT" :key="m.id" :value="m.id">{{ m.name }}</option>
              </select>
              <select v-model="mapProof.v" class="inp" style="flex: 0 0 120px" :disabled="readonly">
                <option value="">旁证…</option>
                <option v-for="v in OPT.map_proof" :key="v" :value="v">{{ v }}</option>
              </select>
              <button type="button" class="btn primary" :disabled="readonly" @click="addMap">记一条</button>
            </div>
            <div v-if="symCandidates.length" class="sym-pool">
              <span class="pool-label">症状候选 {{ symCandidates.length }} · 点选填入，回车记一条；直接输入即自定义</span>
              <div class="pool-chips">
                <button
                  v-for="s in symCandidates"
                  :key="s"
                  type="button"
                  class="chip"
                  :class="{ on: mapSym.v === s }"
                  :disabled="readonly"
                  @click="pickSym(s)"
                >{{ s }}</button>
              </div>
            </div>
            <div class="list">
              <p v-if="!doc.diff.map.length" class="empty">尚无对接记录。上方填症候、选经脉与旁证，回车或点「记一条」。</p>
              <div v-for="(r, i) in doc.diff.map" :key="i" class="mline">
                <span class="ab">症</span>
                <input v-model="r.sym" class="inp" :disabled="readonly" placeholder="症候描述" />
                <select v-model="r.mer" class="inp" :disabled="readonly">
                  <option value="">经脉…</option>
                  <option v-for="m in ALL_MER_SELECT" :key="m.id" :value="m.id">{{ m.name }}</option>
                </select>
                <select v-model="r.proof" class="inp" :disabled="readonly">
                  <option value="">旁证…</option>
                  <option v-for="v in OPT.map_proof" :key="v" :value="v">{{ v }}</option>
                </select>
                <button type="button" class="del" title="删除" :disabled="readonly" @click="removeMap(i)">×</button>
              </div>
            </div>
            <p class="hint">{{ mapGap }} 新增行默认沿用上一行的经脉与旁证，下拉可随时改。</p>
            <div class="aline">
              <label>结果</label>
              <Chips :disabled="readonly" :model-value="doc.diff.result" :options="OPT.map_result" single @update:model-value="setResult" />
            </div>
            <p class="hint">
              对接不上时：先考虑异常属于既往病痕迹或症状尚未显现；有症而经络无异常，多为经络疲劳或紊乱，须先调经络再重新察经辨经。确有难辨者，可舍症从脉或舍脉从症。
            </p>
          </article>

          <!-- 4 辨经结论 -->
          <article class="blk">
            <header>
              <span class="n">4</span>
              <h3>辨经结论</h3><PrevFillBtn :doc="doc" :prev-doc="prevDoc" :paths="['diff.primary', 'diff.secondary', 'diff.relation', 'diff.layer', 'diff.otherWhy', 'diff.mechanism', 'dx.tcm', 'dx.west']" :disabled="readonly" @notice="emit('notice', $event)" />
              <small>病变经脉即与主症及其症候结构直接对接的经脉</small>
            </header>
            <label class="f"><span>病变经脉（主病经，单选）</span></label>
            <Chips :disabled="readonly" :model-value="doc.diff.primary" :options="MER12_IDS" :labels="MER12_LABELS" :dots="MER12_DOTS" single @update:model-value="setPrimary" />
            <div class="aline">
              <label>受累经脉</label>
              <Chips :disabled="readonly" v-model="doc.diff.secondary" :options="MER12_IDS" :labels="MER12_LABELS" :dots="MER12_DOTS" />
            </div>
            <div class="aline">
              <label>经间关系</label>
              <Chips :disabled="readonly" :model-value="doc.diff.relation" :options="OPT.dx_relation" single @update:model-value="setRelation" />
            </div>
            <div class="aline">
              <label>病变层次</label>
              <Chips :disabled="readonly" v-model="doc.diff.layer" :options="OPT.layers" />
            </div>
            <div class="aline">
              <label>其余异常经性质</label>
              <Chips :disabled="readonly" v-model="doc.diff.otherWhy" :options="OPT.abn_other" />
            </div>
            <div class="upstroke">
              <b>上诊辨经</b>
              <span class="v">{{ prev ? `${mName(prev.primary)}｜${prev.secondary.map(mName).join('、') || '无受累经'}` : '—' }}</span>
              <span class="grow" />
              <button type="button" class="btn sm" :disabled="readonly" @click="emit('prev-action', 'mer')">同上诊经络</button>
              <button type="button" class="btn sm" :disabled="readonly" @click="emit('prev-action', 'mech')">同上诊病机</button>
            </div>
            <label class="f">
              <span>病机一句话</span>
              <input
                v-model="doc.diff.mechanism"
                class="inp"
                :disabled="readonly"
                placeholder="如：脾虚湿蕴，湿邪下注；肺经风热，肠腑不通"
              />
            </label>
            <div class="row r2">
              <label class="f">
                <span>中医诊断</span>
                <input v-model="doc.dx.tcm" class="inp" :disabled="readonly" placeholder="如：湿疹（脾虚湿蕴）/ 痤疮（肺经风热）" />
              </label>
              <label class="f">
                <span>西医参考诊断</span>
                <input v-model="doc.dx.west" class="inp" :disabled="readonly" placeholder="如：湿疹 / 痤疮" />
              </label>
            </div>
          </article>
        </div>

        <!-- 右侧辨经汇总 -->
        <aside class="exam-side">
          <div class="sub core">
            <span>辨经汇总（逐经 · 多条异常经对照）</span><span class="fcount">{{ diffCount }}</span>
          </div>
          <div class="list">
            <p v-if="!abnList.length" class="empty">
              尚未勾选异常经脉：可在左上「异常经脉」勾选，或点「取本节诊察经脉」一键带入。
            </p>
            <div v-for="c in diffCards" :key="c.m" class="finding">
              <div class="fhead">
                <span class="mchip" :class="{ pri: c.pri }">
                  <i class="dot" :style="{ background: c.color }" />{{ c.name }}
                </span>
                <span class="mchip" :class="{ pri: c.pri }">{{ c.role }}</span>
              </div>
              <div class="fbody">
                <div class="diff-line">
                  诊察：
                  <template v-if="c.n">
                    <b>{{ c.n }}</b> 条
                    <template v-if="c.acts.length"> <i v-for="a in c.acts" :key="a" class="ab" :class="a">{{ a }}</i></template>
                    <template v-if="c.sides"> · {{ c.sides }}</template>
                    <template v-if="c.linked"> · 主症相关 <b>{{ c.linked }}</b></template>
                  </template>
                  <template v-else>第二节无此经记录</template>
                </div>
                <div class="diff-line">
                  对接：
                  <template v-if="c.mapsLen">
                    <b>{{ c.mapsLen }}</b> 条<template v-if="c.syms.length">：{{ c.syms.join('；') }}</template>
                    <template v-if="c.proofs.length"> · 旁证：{{ c.proofs.join('、') }}</template>
                    <template v-else> · 缺旁证</template>
                  </template>
                  <template v-else><span class="nogap">尚无对接记录</span></template>
                </div>
              </div>
            </div>
          </div>
          <p v-if="diffGap" class="hint">{{ diffGap }}</p>
          <p class="hint">自动汇总自左列：异常经脉勾选、第二节诊察记录、对接总表与辨经结论；逐经看诊察依据与对接是否齐。</p>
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
.body {
  padding: 12px 14px;
  display: flex;
  flex-direction: column;
  gap: 11px;
  border-radius: 0 0 8px 8px;
}
.bg-s3 {
  background: #e9f4e6;
}
@media (prefers-color-scheme: dark) {
  .bg-s3 {
    background: color-mix(in srgb, #3c8a4f 12%, var(--bg));
  }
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
.blk > header .prev-fill {
  margin-left: 6px;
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
.row {
  display: grid;
  gap: 9px;
}
.r2 {
  grid-template-columns: repeat(2, minmax(0, 1fr));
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
  min-width: 58px;
  width: auto;
  white-space: nowrap;
  padding-right: 4px;
  width: 58px;
}
.blk .aline :deep(.chips) {
  flex: 1;
  min-width: 0;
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
.hint {
  margin: 0;
  font-size: 11px;
  color: var(--text-2);
  line-height: 1.6;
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
.inline {
  display: flex;
  gap: 6px;
  align-items: center;
  flex-wrap: wrap;
}
.inline .inp:first-child {
  flex: 1;
  min-width: 120px;
}
.sym-pool {
  display: flex;
  flex-direction: column;
  gap: 5px;
  border: 1px dashed var(--border);
  border-radius: 7px;
  padding: 7px 8px;
  background: var(--bg-2);
}
.pool-label {
  font-size: 11px;
  color: var(--text-2);
}
.pool-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
}
.pool-chips .chip {
  border: 1px solid var(--border);
  background: var(--bg);
  color: var(--text-2);
  border-radius: 999px;
  padding: 3px 9px;
  min-height: 26px;
  font-size: 11.5px;
  line-height: 1.2;
  cursor: pointer;
  font-family: inherit;
}
.pool-chips .chip:hover:not(:disabled) {
  border-color: var(--accent);
  color: var(--text);
}
.pool-chips .chip.on {
  background: var(--accent);
  border-color: var(--accent);
  color: #fff;
}
.pool-chips .chip:disabled {
  cursor: default;
  opacity: 0.75;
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
  line-height: 1.6;
}
.mline {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 5px 6px;
  border-radius: 5px;
  background: var(--bg-2);
  flex-wrap: wrap;
}
.mline .inp {
  min-height: 30px;
  padding: 3px 7px;
  font-size: 12px;
}
.mline input {
  flex: 1 1 160px;
  min-width: 110px;
}
.mline select {
  flex: 0 0 150px;
}
.mline select + select {
  flex: 0 0 118px;
}
.mline .del {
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
.finding {
  display: flex;
  flex-direction: column;
  align-items: stretch;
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
.diff-line .ab {
  font-size: 10px;
}
.nogap {
  margin-left: auto;
  color: var(--danger);
  border: 1px solid color-mix(in srgb, var(--danger) 45%, transparent);
  border-radius: 999px;
  padding: 1px 8px;
  font-size: 10.5px;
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
  background: currentColor;
  opacity: 0.8;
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
@media (max-width: 560px) {
  .r2 {
    grid-template-columns: 1fr;
  }
}
</style>
