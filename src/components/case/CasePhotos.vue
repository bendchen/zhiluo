<script setup lang="ts">
/**
 * 病例附图：**只收图片**（选文件 / 粘贴 / 拖入三条入口汇到一处）。
 *
 * 与笔记插图走同一条后端通道 —— `add_note_image_file_cmd` / `add_note_image_data_cmd`
 * 把字节写进笔记包 `index_files/`，返回相对条目名（同名同内容去重、非图片按魔数拒收）。
 * `case.json` 只存条目名，所以：
 * - 缩略图用 `wiznote://{guid}/{entry}` 读（与阅读器同一个协议、同一份包）；
 * - 正文由 `caseMarkdown()` 拼 `![图注](index_files/…)`，绝不写宿主协议。
 *
 * **必须先建篇**：没有笔记包，图片无处落盘。这里不偷偷调保存来建篇 ——
 * `caseTitle()` 含姓名与主诉，悄悄建出来的是一篇「未命名 · 第1诊」的空笔记
 * （与 `CaseStudio` 顶部"首次保存才建篇"的理由同一个），只提示用户先保存一次。
 *
 * 删除只摘引用、不删包内文件：同一张图可能被正文或别的病例引用，
 * 且后端也没有"删包内条目"的命令（删除是笔记级操作）。
 */
import { ref } from 'vue'
import { api, writeErrorText } from '../../api'
import type { CasePhoto } from '../../case/types'
import {
  buildPastePayload,
  bytesToBase64,
  dataUriToBase64,
  decidePaste,
  extractDataUris,
} from '../../noteimage'

const props = defineProps<{ photos: CasePhoto[]; guid: string | null }>()
const emit = defineEmits<{
  (e: 'update:photos', v: CasePhoto[]): void
  (e: 'dirty'): void
  (e: 'notice', msg: string): void
}>()

const busy = ref(false)
const err = ref('')
/** 放大查看的那张（null = 没开） */
const zoom = ref<CasePhoto | null>(null)
const dropOn = ref(false)
/** 粘贴区：得先点一下拿焦点，`⌘V` 才落到这里（不能让整个表单拦截粘贴，否则输框粘不了字） */
const zone = ref<HTMLElement | null>(null)

/** 缩略图地址：包内相对条目 → 宿主协议（只在渲染时用，绝不写进 case.json） */
function srcOf(p: CasePhoto): string {
  return props.guid ? `wiznote://${props.guid}/${p.entry}` : ''
}

/** 三条入口共用的前置判断：未建篇 / 正在上传都不许再来一张 */
function ready(): boolean {
  if (!props.guid) {
    emit('notice', '先保存一次病例（建篇）后再插入图片')
    zone.value?.focus()
    return false
  }
  return true
}

function push(entry: string) {
  emit('update:photos', [...props.photos, { entry, caption: '' }])
  emit('dirty')
}

async function uploadB64(b64: string, name: string | null) {
  const g = props.guid
  if (!g) return
  const rep = await api.addNoteImageData(g, b64, name)
  push(rep.entry)
}

/** 选文件：后端读用户刚选过的路径（不给 WebView 万能钥匙），与笔记插图同一条路 */
async function pickFiles() {
  if (busy.value || !ready()) return
  busy.value = true
  err.value = ''
  try {
    const { open } = await import('@tauri-apps/plugin-dialog')
    const sel = await open({
      multiple: true,
      title: '选择要加入病例的图片',
      filters: [{ name: '图片', extensions: ['png', 'jpg', 'jpeg', 'gif', 'webp', 'bmp', 'svg'] }],
    })
    const list = Array.isArray(sel) ? sel : typeof sel === 'string' ? [sel] : []
    for (const path of list) {
      try {
        const g = props.guid
        if (!g) break
        const rep = await api.addNoteImageFile(g, path)
        push(rep.entry)
      } catch (e) {
        // 一张失败不挡后面的：错误摆出来，继续下一张
        err.value = writeErrorText(e)
      }
    }
  } catch (e) {
    err.value = writeErrorText(e)
  } finally {
    busy.value = false
  }
}

async function addFiles(files: File[]) {
  const only = files.filter((f) => f.type.startsWith('image/') || /\.(png|jpe?g|gif|webp|bmp|svg)$/i.test(f.name))
  if (!only.length) {
    emit('notice', '只支持图片（png / jpg / gif / webp / bmp / svg）')
    return
  }
  for (const f of only) {
    try {
      const buf = await f.arrayBuffer()
      await uploadB64(bytesToBase64(new Uint8Array(buf)), f.name || null)
    } catch (e) {
      err.value = writeErrorText(e)
    }
  }
}

/** 粘贴：截图 / 复制的图片文件，或网页复制来的内嵌 data: URI，两种形态都收 */
async function onPaste(e: ClipboardEvent) {
  const payload = buildPastePayload(e)
  const kind = decidePaste(payload)
  if (kind === 'none') return // 普通文字粘贴：放它走默认行为
  e.preventDefault()
  if (busy.value || !ready()) return
  busy.value = true
  err.value = ''
  try {
    if (kind === 'files') await addFiles(payload.files)
    else {
      const raw = kind === 'text-data' ? payload.text : payload.html
      for (const uri of extractDataUris(raw)) {
        try {
          await uploadB64(dataUriToBase64(uri), null)
        } catch (e) {
          err.value = writeErrorText(e)
        }
      }
    }
  } finally {
    busy.value = false
  }
}

async function onDrop(e: DragEvent) {
  dropOn.value = false
  const files = Array.from(e.dataTransfer?.files ?? [])
  if (!files.length || busy.value || !ready()) return
  busy.value = true
  err.value = ''
  try {
    await addFiles(files)
  } finally {
    busy.value = false
  }
}

function setCaption(i: number, v: string) {
  const next = props.photos.slice()
  next[i] = { ...next[i], caption: v.slice(0, 80) }
  emit('update:photos', next)
  emit('dirty')
}

function remove(i: number) {
  const next = props.photos.slice()
  next.splice(i, 1)
  emit('update:photos', next)
  emit('dirty')
  emit('notice', '已从病例移除这张图（笔记包内的文件保留）')
}
</script>

<template>
  <div class="photos">
    <div class="head">
      <span class="sub">图片 · 舌象 / 局部 / 操作</span>
      <span class="grow"></span>
      <button type="button" class="btn sm" :disabled="busy || !guid" @click="pickFiles">
        {{ busy ? '写入中…' : '＋ 选择图片' }}
      </button>
    </div>

    <div
      ref="zone"
      class="zone"
      :class="{ on: dropOn, off: !guid }"
      tabindex="0"
      title="点这里后可 ⌘V 粘贴剪贴板里的图片，也可以把图片拖进来"
      @paste="onPaste"
      @dragover.prevent="dropOn = true"
      @dragleave.prevent="dropOn = false"
      @drop.prevent="onDrop"
    >
      <span v-if="!guid">尚未建篇 —— 保存一次后，图片才有地方落盘</span>
      <span v-else-if="busy">正在写入笔记包…</span>
      <span v-else>点这里后 <b>⌘V</b> 粘贴截图，或把图片拖进来（只收图片）</span>
    </div>

    <p v-if="err" class="err">{{ err }}</p>

    <div v-if="photos.length" class="grid">
      <figure v-for="(p, i) in photos" :key="p.entry + i" class="fig">
        <button type="button" class="thumb" title="点击放大" @click="zoom = p">
          <img :src="srcOf(p)" :alt="p.caption || '病例附图'" />
        </button>
        <div class="cap">
          <input
            class="inp"
            :value="p.caption"
            maxlength="80"
            placeholder="图注：舌象（治疗前）…"
            @input="setCaption(i, ($event.target as HTMLInputElement).value)"
          />
          <button type="button" class="del" title="从病例移除（包内文件保留）" @click="remove(i)">×</button>
        </div>
      </figure>
    </div>

    <p v-if="photos.length" class="hint">
      图片存在笔记包 <code>index_files/</code> 内；点「生成正文」后才会出现在 note.md 与阅读器里。
    </p>

    <div v-if="zoom" class="zoom" @click.self="zoom = null">
      <div class="zbox">
        <img :src="srcOf(zoom)" :alt="zoom.caption || '病例附图'" />
        <div class="zbar">
          <span>{{ zoom.caption || zoom.entry }}</span>
          <button type="button" class="btn sm" @click="zoom = null">关闭</button>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.photos {
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.head {
  display: flex;
  align-items: center;
  gap: 8px;
}
.grow {
  flex: 1;
}
.sub {
  font-size: 11.5px;
  font-weight: 600;
  color: var(--text-2);
  border-left: 3px solid var(--border);
  padding-left: 7px;
}
.zone {
  border: 1px dashed var(--border);
  border-radius: 6px;
  padding: 10px;
  font-size: 11.5px;
  color: var(--text-2);
  text-align: center;
  line-height: 1.6;
  outline: none;
  cursor: text;
}
.zone:focus,
.zone.on {
  border-color: var(--accent);
  color: var(--text);
}
.zone.off {
  opacity: 0.75;
  cursor: default;
}
.grid {
  display: flex;
  flex-wrap: wrap;
  gap: 10px;
}
.fig {
  margin: 0;
  width: 132px;
  display: flex;
  flex-direction: column;
  gap: 4px;
}
.thumb {
  padding: 0;
  border: 1px solid var(--border);
  border-radius: 6px;
  background: var(--bg);
  overflow: hidden;
  cursor: zoom-in;
  height: 96px;
}
.thumb:hover {
  border-color: var(--accent);
}
.thumb img {
  width: 100%;
  height: 100%;
  object-fit: cover;
  display: block;
}
.cap {
  display: flex;
  gap: 4px;
  align-items: center;
}
.inp {
  width: 100%;
  min-width: 0;
  border: 1px solid var(--border);
  border-radius: 6px;
  background: var(--bg);
  color: var(--text);
  padding: 3px 6px;
  font-size: 11.5px;
  font-family: inherit;
  outline: none;
}
.inp:focus {
  border-color: var(--accent);
}
.del {
  flex: none;
  border: 1px solid var(--border);
  background: var(--bg-2);
  color: var(--text-2);
  border-radius: 6px;
  width: 22px;
  height: 22px;
  line-height: 1;
  cursor: pointer;
  font-size: 14px;
}
.del:hover {
  color: var(--danger);
  border-color: var(--danger);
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
.btn.sm {
  padding: 3px 9px;
  font-size: 11.5px;
}
.btn:disabled {
  opacity: 0.55;
  cursor: default;
}
.hint {
  margin: 0;
  font-size: 10.5px;
  color: var(--text-2);
  line-height: 1.6;
}
.err {
  margin: 0;
  font-size: 11.5px;
  color: var(--danger);
  line-height: 1.6;
}
.zoom {
  position: fixed;
  inset: 0;
  background: rgba(0, 0, 0, 0.55);
  z-index: 150;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 4vh 4vw;
}
.zbox {
  max-width: 92vw;
  max-height: 92vh;
  background: var(--bg-2);
  border: 1px solid var(--border);
  border-radius: 8px;
  overflow: hidden;
  display: flex;
  flex-direction: column;
}
.zbox img {
  max-width: 92vw;
  max-height: 82vh;
  object-fit: contain;
  display: block;
}
.zbar {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 6px 10px;
  font-size: 11.5px;
  color: var(--text-2);
  border-top: 1px solid var(--border);
}
.zbar span {
  flex: 1;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
</style>
