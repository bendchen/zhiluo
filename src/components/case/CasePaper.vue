<script setup lang="ts">
// 医案预览：把 13 节排成一张「纸」，空字段显示为虚线占位。
//
// 与 `caseMarkdown()` 的关系：这里**故意保留全部 13 节与全部空字段**（虚线占位），
// 因为它的用途是"看还缺什么"；而写进 `note.md` 的正文会省略空字段与未填过的节。
// 两者的节标题/字段名同源（都来自 `composeSections`），所以不会出现"预览有、正文没有"的字段错位。
import { computed } from 'vue'
import { mName, mShort } from '../../case/data.ts'
import { composeSections } from '../../case/text.ts'
import type { CaseDoc, CasePhoto } from '../../case/types.ts'

const props = defineProps<{ doc: CaseDoc; guid?: string | null }>()
const sections = computed(() => composeSections(props.doc))

/** 缩略图：包内相对条目 → 宿主协议（只在渲染时拼，绝不写进 case.json / note.md） */
function srcOf(p: CasePhoto): string {
  return props.guid ? `wiznote://${props.guid}/${p.entry}` : ''
}
</script>

<template>
  <div class="paper">
    <div class="paper-head">
      <div class="t">针灸医案 · 经络辨证</div>
      <div class="sub">定位 · 归经 · 察经 · 辨经 · 立法 · 选穴 · 施术 · 验效</div>
      <div class="seal">经络<br />辨证</div>
    </div>

    <section v-for="sec in sections" :key="sec.no" class="psec">
      <h4>【{{ sec.no }} · {{ sec.t }}】</h4>

      <template v-if="sec.custom === 'findings'">
        <p v-if="!doc.exam.findings.length" class="note empty">◈ ＿＿＿＿（记录阳性反应及所属经）</p>
        <p v-for="(f, i) in doc.exam.findings" :key="i" class="note">
          ◈ <b>{{ f.point }}</b>（{{ mName(f.mer) }}）：{{ f.types.join('、') }}
          <span v-if="f.note" class="dim"> · {{ f.note }}</span>
        </p>
      </template>

      <template v-else>
        <div v-for="[k, v] in sec.lines" :key="k" class="pl">
          <span class="pk">{{ k }}</span>
          <span class="pv" :class="{ empty: !v, warn: sec.warn && k === '禁忌排查' }">{{ v || '＿＿＿＿' }}</span>
        </div>
      </template>

      <template v-if="sec.custom === 'rx'">
        <p v-if="!doc.rx.points.length" class="note empty">◈ ＿＿＿＿（主穴 / 配穴及方义）</p>
        <p v-for="(p, i) in doc.rx.points" :key="i" class="note">
          ◈ <b>{{ p.name }}</b><span v-if="p.code && p.code !== 'EX'"> {{ p.code }}</span
          >（{{ mShort(p.mer) }}·{{ p.role }}）— <span class="dim">{{ p.rationale || '方义待补' }}</span>
        </p>
      </template>
    </section>

    <section v-if="doc.photos.length" class="psec">
      <h4>【附 · 图片】</h4>
      <div class="pfigs">
        <figure v-for="(p, i) in doc.photos" :key="p.entry + i" class="pfig">
          <img v-if="guid" :src="srcOf(p)" :alt="p.caption || '病例附图'" />
          <div v-else class="note empty">（尚未建篇，图片存进笔记包后这里才显示）</div>
          <figcaption>{{ p.caption || '（未注）' }}</figcaption>
        </figure>
      </div>
    </section>

    <div class="sign">医师签名：{{ doc.meta.doctor || '＿＿＿＿' }} · {{ doc.meta.date }}</div>
    <p class="foot">预览保留空字段以便核对；「生成正文」写进笔记时会省略空字段与未填过的节。</p>
  </div>
</template>

<style scoped>
.paper {
  background: var(--bg-2);
  border: 1px solid var(--border);
  border-radius: 8px;
  padding: 16px 18px 20px;
  font-size: 12.5px;
  line-height: 1.7;
  color: var(--text);
}
.paper-head {
  position: relative;
  text-align: center;
  padding-bottom: 10px;
  margin-bottom: 10px;
  border-bottom: 1px solid var(--border);
}
.paper-head .t {
  font-size: 15px;
  font-weight: 700;
  letter-spacing: 2px;
}
.paper-head .sub {
  font-size: 10.5px;
  color: var(--text-2);
  letter-spacing: 1px;
  margin-top: 2px;
}
.seal {
  position: absolute;
  right: 0;
  top: 0;
  font-size: 9px;
  line-height: 1.15;
  color: #b4651f;
  border: 1px solid #b4651f;
  border-radius: 3px;
  padding: 2px 4px;
  opacity: 0.75;
  text-align: center;
}
.psec {
  margin-bottom: 12px;
}
.psec h4 {
  margin: 0 0 4px;
  font-size: 12px;
  font-weight: 700;
  color: var(--text);
}
.pl {
  display: flex;
  gap: 8px;
  align-items: baseline;
}
.pk {
  flex: none;
  width: 4.5em;
  color: var(--text-2);
  font-size: 11.5px;
}
.pv {
  flex: 1;
  min-width: 0;
  word-break: break-word;
}
.pv.empty,
.note.empty {
  color: var(--text-2);
  opacity: 0.5;
}
.pv.warn {
  color: var(--danger);
  font-weight: 600;
}
.note {
  margin: 1px 0 1px 0.4em;
  font-size: 12px;
}
.dim {
  color: var(--text-2);
}
.pfigs {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  margin-top: 2px;
}
.pfig {
  margin: 0;
  width: 104px;
}
.pfig img {
  width: 100%;
  height: 78px;
  object-fit: cover;
  border: 1px solid var(--border);
  border-radius: 4px;
  display: block;
  background: var(--bg);
}
.pfig figcaption {
  font-size: 10.5px;
  color: var(--text-2);
  line-height: 1.5;
  margin-top: 2px;
  word-break: break-word;
}
.sign {
  margin-top: 14px;
  padding-top: 8px;
  border-top: 1px solid var(--border);
  font-size: 11.5px;
  color: var(--text-2);
  text-align: right;
}
.foot {
  margin: 8px 0 0;
  font-size: 10.5px;
  color: var(--text-2);
  opacity: 0.8;
  line-height: 1.55;
}
</style>
