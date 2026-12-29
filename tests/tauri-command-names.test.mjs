/**
 * 回归哨兵：前端 invoke() 的字面量命令名必须在 Tauri 的 generate_handler! 中注册。
 *
 * 2026-11-21 实测缺陷：库视图选中「全部笔记」→「＋目录」→ 创建，报
 * `Command create_library_folder not found`。根因是 api.ts 的前端封装写了
 * `invoke('create_library_folder')`，而 Rust 端注册的命令叫 `create_folder_cmd`
 * （commands.rs 的 #[tauri::command] pub async fn create_folder_cmd）。
 * Tauri 对不存在的命令名是运行时报错，TypeScript 编译期看不出来 —— 所以这条
 * 契约只能在源码层面钉住。
 */
import { test } from 'node:test'
import assert from 'node:assert/strict'
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const ROOT = path.join(path.dirname(fileURLToPath(import.meta.url)), '..')
const SRC = path.join(ROOT, 'src')
const LIB_RS = path.join(ROOT, 'src-tauri', 'src', 'lib.rs')

/** 递归收集 src/ 下的 .ts / .vue */
function walk(dir) {
  const out = []
  for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
    const p = path.join(dir, e.name)
    if (e.isDirectory()) out.push(...walk(p))
    else if (/\.(ts|vue)$/.test(e.name)) out.push(p)
  }
  return out
}

/** 粗暴但够用的注释剥离，避免文档注释里的 invoke 示例被当成真实调用 */
function stripComments(text) {
  return text
    .replace(/<!--[\s\S]*?-->/g, '')
    .replace(/\/\*[\s\S]*?\*\//g, '')
    .replace(/^\s*\/\/.*$/gm, '')
    .replace(/\/\/[^\n]*/g, '')
}

/** generate_handler![commands::foo, commands::bar, ...] ⇒ Set('foo', 'bar') */
function registeredCommands() {
  const rs = fs.readFileSync(LIB_RS, 'utf8')
  const m = rs.match(/generate_handler!\s*\[([\s\S]*?)\]/)
  assert.ok(m, '在 src-tauri/src/lib.rs 里找不到 generate_handler! 列表')
  return new Set(
    m[1]
      .split(',')
      .map((s) => s.trim())
      .filter(Boolean)
      .map((s) => s.split('::').pop())
  )
}

test('前端所有 invoke 命令名都已在 Tauri 注册', () => {
  const registered = registeredCommands()
  const missing = []
  for (const f of walk(SRC)) {
    const code = stripComments(fs.readFileSync(f, 'utf8'))
    for (const m of code.matchAll(/\binvoke\s*(?:<[^>]*>)?\s*\(\s*['"]([^'"]+)['"]/g)) {
      if (!registered.has(m[1])) missing.push(`${path.relative(SRC, f)}  invoke('${m[1]}')`)
    }
  }
  assert.deepEqual(
    missing,
    [],
    '以下 invoke 名在 generate_handler! 中没有注册，运行时会报 Command not found：\n' +
      missing.join('\n')
  )
})

test('「新建目录」的 IPC 名钉死为 create_folder_cmd', () => {
  const api = fs.readFileSync(path.join(SRC, 'api.ts'), 'utf8')
  assert.match(
    api,
    /createLibraryFolder:\s*\(path:\s*string\)\s*=>\s*invoke<string>\('create_folder_cmd',\s*\{ path \}\)/,
    '新建目录前端封装与 Rust 命令名不一致'
  )
})

test('「删除空目录」的 IPC 名钉死为 delete_folder_cmd，且只在空目录节点露出入口', () => {
  const api = fs.readFileSync(path.join(SRC, 'api.ts'), 'utf8')
  assert.match(
    api,
    /deleteLibraryFolder:\s*\(path:\s*string\)\s*=>\s*invoke<string>\('delete_folder_cmd',\s*\{ path \}\)/,
    '删除空目录前端封装与 Rust 命令名不一致'
  )
  const tree = fs.readFileSync(path.join(SRC, 'components', 'TreeItem.vue'), 'utf8')
  assert.match(tree, /total_count === 0/, '删除入口必须限定 0 篇目录')
  assert.match(tree, /children\.length === 0/, '含子目录的目录不算空目录')
  assert.match(tree, /emit\('delete-folder', node\.path\)/, '目录节点必须抛出 delete-folder')
  const app = fs.readFileSync(path.join(SRC, 'App.vue'), 'utf8')
  assert.match(app, /@delete-folder="onDeleteFolder"/, 'App 必须接住 delete-folder')
  assert.match(app, /api\.deleteLibraryFolder\(path\)/, '确认后必须调用删除空目录 IPC')
})

test('「预约数据」的 IPC 名钉死为 get/save_appointment_data_cmd', () => {
  const api = fs.readFileSync(path.join(SRC, 'api.ts'), 'utf8')
  assert.match(
    api,
    /getAppointmentData:\s*\(guid:\s*string\)\s*=>\s*invoke<string \| null>\('get_appointment_data_cmd',\s*\{ guid \}\)/,
    '预约读前端封装与 Rust 命令名不一致'
  )
  assert.match(
    api,
    /saveAppointmentData:\s*\(guid:\s*string,\s*json:\s*string\)\s*=>\s*invoke<NoteWriteReport>\('save_appointment_data_cmd',\s*\{ guid,\s*json \}\)/,
    '预约写前端封装与 Rust 命令名不一致'
  )
})
