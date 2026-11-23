-- ⚠️ 本文件是 acupuncture-notes/case_dict.schema.sql 的**内嵌副本**（2026-11-13 复制，勿手改）：
-- 源文件由 acupuncture-notes/Qwen_html.html 的内联常量生成，casedict.rs 用 include_str! 读取。
-- 改种子请改源文件后重新复制，并同步递增 meta.seed_version。

-- 病例向导「常用列表字段」字典库（样例）
-- 生成自 acupuncture-notes/Qwen_html.html 的内联常量；可直接用 sqlite3 打开。
-- 注意：这是应用配置库，不是笔记清单库 export.db，不要放进笔记目录。
PRAGMA journal_mode=WAL;
PRAGMA foreign_keys=ON;

CREATE TABLE meta(
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
);

-- 字段组：一个下拉 / 一组 chip 对应一行，bind_path 是病例 JSON 里的字段路径
CREATE TABLE dict_group(
  code       TEXT PRIMARY KEY,
  label      TEXT NOT NULL,
  bind_path  TEXT NOT NULL,
  widget     TEXT NOT NULL CHECK(widget IN ('select','chips')),
  multi      INTEGER NOT NULL DEFAULT 0,
  enabled    INTEGER NOT NULL DEFAULT 1,
  sort       INTEGER NOT NULL DEFAULT 0,
  remark     TEXT NOT NULL DEFAULT ''
);

-- 选项：code 是写进病例的稳定键，label 只管显示；改 label 不会打断历史病例
CREATE TABLE dict_item(
  group_code     TEXT NOT NULL REFERENCES dict_group(code),
  code           TEXT NOT NULL,
  label          TEXT NOT NULL,
  hint           TEXT NOT NULL DEFAULT '',
  meridians_json TEXT NOT NULL DEFAULT '[]',
  extra_json     TEXT NOT NULL DEFAULT '{}',
  sort           INTEGER NOT NULL DEFAULT 0,
  enabled        INTEGER NOT NULL DEFAULT 1,
  origin         TEXT NOT NULL DEFAULT 'seed' CHECK(origin IN ('seed','user')),
  PRIMARY KEY(group_code, code)
) WITHOUT ROWID;
CREATE INDEX idx_item_show ON dict_item(group_code, enabled, sort);

-- 经络主数据：归经提示里的 TE / GB 等 id 在这里查得到
CREATE TABLE meridian(
  code  TEXT PRIMARY KEY,
  name  TEXT NOT NULL,
  short TEXT NOT NULL DEFAULT '',
  six   TEXT NOT NULL DEFAULT '',
  color TEXT NOT NULL DEFAULT '',
  sort  INTEGER NOT NULL DEFAULT 0
);

-- 症状分区：还原成代码原来的 [label, [经脉...], hint] 形状
CREATE VIEW v_region AS
SELECT code, label, hint, meridians_json, sort
FROM dict_item
WHERE group_code='region' AND enabled=1
ORDER BY sort;

-- 统一取数视图：前端 / Rust 只要按 group_code 查这一个视图
CREATE VIEW v_option AS
SELECT g.code AS group_code, g.bind_path, g.widget, g.multi,
       i.code, i.label, i.hint, i.meridians_json, i.extra_json, i.sort, i.origin
FROM dict_group g JOIN dict_item i ON i.group_code=g.code
WHERE g.enabled=1 AND i.enabled=1;


-- ---------- 元数据 ----------
INSERT INTO meta(key,value) VALUES('schema_version','1'),('seed_version','qwen-html-20261113'),('generated_at','2026-11-13T18:10:19');

-- ---------- 字段组 ----------
INSERT INTO dict_group(code,label,bind_path,widget,multi,enabled,sort,remark) VALUES('region','症状分区','chief.region','select',0,1,1,'下拉选项 + 归经提示 + 关联经脉');
INSERT INTO dict_group(code,label,bind_path,widget,multi,enabled,sort,remark) VALUES('gender','性别','meta.gender','select',0,1,2,'');
INSERT INTO dict_group(code,label,bind_path,widget,multi,enabled,sort,remark) VALUES('side','侧别','chief.side','select',0,1,3,'');
INSERT INTO dict_group(code,label,bind_path,widget,multi,enabled,sort,remark) VALUES('compare','左右对比','exam.compare','select',0,1,4,'');
INSERT INTO dict_group(code,label,bind_path,widget,multi,enabled,sort,remark) VALUES('relation','经间关系','diff.relation','select',0,1,5,'');
INSERT INTO dict_group(code,label,bind_path,widget,multi,enabled,sort,remark) VALUES('trigger','诱因','history.triggers','chips',1,1,6,'');
INSERT INTO dict_group(code,label,bind_path,widget,multi,enabled,sort,remark) VALUES('ftype','阳性反应类型','exam.findings[].types','chips',1,1,7,'');
INSERT INTO dict_group(code,label,bind_path,widget,multi,enabled,sort,remark) VALUES('contra','禁忌与风险筛查','exam.contra','chips',1,1,8,'');
INSERT INTO dict_group(code,label,bind_path,widget,multi,enabled,sort,remark) VALUES('layer','病变层次','diff.layer','select',0,1,9,'');
INSERT INTO dict_group(code,label,bind_path,widget,multi,enabled,sort,remark) VALUES('rule','经典治则','tx.rules','chips',1,1,10,'');
INSERT INTO dict_group(code,label,bind_path,widget,multi,enabled,sort,remark) VALUES('combo','配穴法','rx.combos','chips',1,1,11,'');
INSERT INTO dict_group(code,label,bind_path,widget,multi,enabled,sort,remark) VALUES('tech','补泻手法','op.techniques','chips',1,1,12,'');
INSERT INTO dict_group(code,label,bind_path,widget,multi,enabled,sort,remark) VALUES('position','体位','op.position','select',0,1,13,'');
INSERT INTO dict_group(code,label,bind_path,widget,multi,enabled,sort,remark) VALUES('moxa','灸法','op.moxa','select',0,1,14,'');
INSERT INTO dict_group(code,label,bind_path,widget,multi,enabled,sort,remark) VALUES('moxa_feel','灸感','op.moxaFeel','chips',1,1,15,'');
INSERT INTO dict_group(code,label,bind_path,widget,multi,enabled,sort,remark) VALUES('other','其他疗法','op.others','chips',1,1,16,'');
INSERT INTO dict_group(code,label,bind_path,widget,multi,enabled,sort,remark) VALUES('advice','医嘱','plan.advice','chips',1,1,17,'');
INSERT INTO dict_group(code,label,bind_path,widget,multi,enabled,sort,remark) VALUES('freq','频次','plan.freq','select',0,1,18,'');
INSERT INTO dict_group(code,label,bind_path,widget,multi,enabled,sort,remark) VALUES('quality','症状性质','trace.qualities','chips',1,1,19,'extra_json.nature = 对应病性线索');
INSERT INTO dict_group(code,label,bind_path,widget,multi,enabled,sort,remark) VALUES('nature','病性','diff.natures','chips',1,1,20,'extra_json.mech = 病机句式模板');

-- ---------- 选项（种子） ----------
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('region','region_01','前额 / 眉棱骨','阳明经上额循面——前额痛多归阳明','["ST", "LI"]','{}',1,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('region','region_02','颞侧 / 偏头 / 耳周','手足少阳循耳前后布颞颥——偏头痛归少阳','["TE", "GB"]','{}',2,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('region','region_03','后枕 / 项背','太阳上额交巅下项挟脊——枕项痛归太阳','["BL", "GV"]','{}',3,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('region','region_04','巅顶','厥阴连目系上出额与督脉会于巅','["LR", "GV"]','{}',4,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('region','region_05','面部 / 口齿','阳明环唇入齿；面瘫多取手足阳明','["ST", "LI"]','{}',5,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('region','region_06','目系 / 眼','肝开窍于目；睛明属太阳，目系属厥阴','["LR", "BL", "KI"]','{}',6,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('region','region_07','耳 / 听力','三经皆入耳中——耳病首查手足少阳','["TE", "SI", "GB"]','{}',7,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('region','region_08','咽喉','肺经循喉咙，肾经挟舌本，任脉至咽喉','["LU", "KI", "CV"]','{}',8,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('region','region_09','胸胁 / 侧胸','厥阴布胁肋，少阳循胸过季胁','["LR", "GB", "PC"]','{}',9,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('region','region_10','脘腹正中','任脉行腹中线，阳明挟脐，太阴上腹','["CV", "ST", "SP"]','{}',10,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('region','region_11','少腹 / 前阴','肝经过阴器抵小腹；任起胞中','["LR", "CV", "KI"]','{}',11,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('region','region_12','腰脊正中','督脉循脊里；太阳挟脊两侧','["GV", "BL"]','{}',12,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('region','region_13','腰侧 / 带脉区','带脉横绕腰腹，少阳循侧','["DAI", "GB", "BL"]','{}',13,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('region','region_14','肩前 / 上肢外侧前缘','阳明行肩前臑外前廉；肩三针属阳明','["LI", "LU"]','{}',14,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('region','region_15','上肢外侧中线 / 肘外','少阳行外侧中线，太阳行后缘','["TE", "SI"]','{}',15,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('region','region_16','上肢内侧前缘','太阴行内侧前缘，至拇指','["LU"]','{}',16,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('region','region_17','上肢内侧中线 / 掌中','厥阴行内侧中线，入掌中','["PC"]','{}',17,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('region','region_18','上肢内侧后缘 / 小指','少阴行内侧后缘，至小指交太阳','["HT", "SI"]','{}',18,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('region','region_19','下肢后侧 / 腘窝 / 腨','太阳下贯腨内出外踝后——坐骨神经痛后侧型','["BL"]','{}',19,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('region','region_20','下肢外侧 / 髀枢','少阳循髀阳出膝外廉——坐骨神经痛外侧型','["GB"]','{}',20,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('region','region_21','下肢内侧前缘','内踝上八寸以下厥阴在前，八寸以上太阴在前','["SP"]','{}',21,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('region','region_22','下肢内侧中线','厥阴行内侧中间，绕阴器','["LR"]','{}',22,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('region','region_23','下肢内侧后缘 / 足心','少阴循内踝后斜走足心','["KI"]','{}',23,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('region','region_24','足跟','肾经循内踝后，太阳出外踝后跟中','["KI", "BL"]','{}',24,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('gender','gender_01','女','','[]','{}',1,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('gender','gender_02','男','','[]','{}',2,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('side','side_01','左侧','','[]','{}',1,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('side','side_02','右侧','','[]','{}',2,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('side','side_03','双侧','','[]','{}',3,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('side','side_04','中线','','[]','{}',4,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('compare','compare_01','左侧反应显著','','[]','{}',1,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('compare','compare_02','右侧反应显著','','[]','{}',2,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('compare','compare_03','双侧对称','','[]','{}',3,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('compare','compare_04','无明显差异','','[]','{}',4,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('relation','relation_01','表里经','','[]','{}',1,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('relation','relation_02','同名经','','[]','{}',2,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('relation','relation_03','交会相关','','[]','{}',3,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('relation','relation_04','母子相生','','[]','{}',4,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('relation','relation_05','无明确关联','','[]','{}',5,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('trigger','trigger_01','风寒湿袭','','[]','{}',1,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('trigger','trigger_02','劳损/姿势','','[]','{}',2,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('trigger','trigger_03','外伤','','[]','{}',3,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('trigger','trigger_04','情志怫郁','','[]','{}',4,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('trigger','trigger_05','饮食不节','','[]','{}',5,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('trigger','trigger_06','久坐久立','','[]','{}',6,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('trigger','trigger_07','其他','','[]','{}',7,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('ftype','ftype_01','压痛','','[]','{}',1,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('ftype','ftype_02','结节','','[]','{}',2,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('ftype','ftype_03','条索','','[]','{}',3,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('ftype','ftype_04','凹陷虚软','','[]','{}',4,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('ftype','ftype_05','温度偏低','','[]','{}',5,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('ftype','ftype_06','温度偏高','','[]','{}',6,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('ftype','ftype_07','色泽改变','','[]','{}',7,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('ftype','ftype_08','血络显现','','[]','{}',8,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('contra','contra_01','妊娠','','[]','{}',1,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('contra','contra_02','出血倾向','','[]','{}',2,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('contra','contra_03','抗凝用药','','[]','{}',3,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('contra','contra_04','晕针史','','[]','{}',4,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('contra','contra_05','心脏起搏器(禁电针)','','[]','{}',5,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('contra','contra_06','皮肤破损感染','','[]','{}',6,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('contra','contra_07','过饥过劳醉酒','','[]','{}',7,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('contra','contra_08','金属植入','','[]','{}',8,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('contra','contra_09','末梢感觉减退','','[]','{}',9,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('contra','contra_10','重要脏器/大血管部位','','[]','{}',10,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('layer','layer_01','皮部','','[]','{}',1,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('layer','layer_02','络脉','','[]','{}',2,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('layer','layer_03','经脉','','[]','{}',3,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('layer','layer_04','经筋','','[]','{}',4,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('layer','layer_05','奇经','','[]','{}',5,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('rule','rule_01','盛则泻之','','[]','{}',1,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('rule','rule_02','虚则补之','','[]','{}',2,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('rule','rule_03','寒则留之','','[]','{}',3,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('rule','rule_04','热则疾之','','[]','{}',4,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('rule','rule_05','陷下则灸之','','[]','{}',5,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('rule','rule_06','菀陈则除之','','[]','{}',6,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('rule','rule_07','不盛不虚以经取之','','[]','{}',7,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('combo','combo_01','本经近远取','','[]','{}',1,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('combo','combo_02','表里·原络配穴','','[]','{}',2,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('combo','combo_03','同名经上下同取','','[]','{}',3,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('combo','combo_04','上下·八脉交会','','[]','{}',4,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('combo','combo_05','前后·俞募配穴','','[]','{}',5,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('combo','combo_06','左右·巨刺缪刺','','[]','{}',6,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('combo','combo_07','阿是/阳性反应点','','[]','{}',7,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('tech','tech_01','平补平泻','','[]','{}',1,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('tech','tech_02','提插补泻','','[]','{}',2,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('tech','tech_03','捻转补泻','','[]','{}',3,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('tech','tech_04','徐疾补泻','','[]','{}',4,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('tech','tech_05','迎随补泻','','[]','{}',5,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('tech','tech_06','呼吸补泻','','[]','{}',6,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('tech','tech_07','开阖补泻','','[]','{}',7,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('position','position_01','仰卧位','','[]','{}',1,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('position','position_02','俯卧位','','[]','{}',2,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('position','position_03','侧卧位','','[]','{}',3,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('position','position_04','坐位','','[]','{}',4,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('position','position_05','仰靠坐位','','[]','{}',5,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('moxa','moxa_01','无','','[]','{}',1,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('moxa','moxa_02','温针灸','','[]','{}',2,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('moxa','moxa_03','艾条温和灸','','[]','{}',3,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('moxa','moxa_04','雀啄灸','','[]','{}',4,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('moxa','moxa_05','回旋灸','','[]','{}',5,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('moxa','moxa_06','隔姜灸','','[]','{}',6,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('moxa','moxa_07','隔附子饼灸','','[]','{}',7,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('moxa','moxa_08','麦粒灸','','[]','{}',8,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('moxa_feel','moxa_feel_01','透热','','[]','{}',1,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('moxa_feel','moxa_feel_02','扩热','','[]','{}',2,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('moxa_feel','moxa_feel_03','传热','','[]','{}',3,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('moxa_feel','moxa_feel_04','局部不热远部热','','[]','{}',4,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('other','other_01','电针','','[]','{}',1,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('other','other_02','刺络放血','','[]','{}',2,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('other','other_03','拔罐','','[]','{}',3,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('other','other_04','皮肤针','','[]','{}',4,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('other','other_05','穴位注射','','[]','{}',5,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('other','other_06','皮内针','','[]','{}',6,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('advice','advice_01','避风寒·患部保暖','','[]','{}',1,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('advice','advice_02','患部热敷','','[]','{}',2,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('advice','advice_03','姿势与用工调整','','[]','{}',3,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('advice','advice_04','导引功能锻炼','','[]','{}',4,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('advice','advice_05','清淡饮食','','[]','{}',5,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('advice','advice_06','情志调摄','','[]','{}',6,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('advice','advice_07','忌生冷','','[]','{}',7,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('freq','freq_01','每日1次','','[]','{}',1,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('freq','freq_02','隔日1次','','[]','{}',2,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('freq','freq_03','每周2次','','[]','{}',3,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('freq','freq_04','每周1次','','[]','{}',4,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('quality','quality_01','胀痛','','[]','{"nature": "气滞"}',1,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('quality','quality_02','刺痛固定','','[]','{"nature": "血瘀"}',2,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('quality','quality_03','冷痛','','[]','{"nature": "寒凝"}',3,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('quality','quality_04','灼痛','','[]','{"nature": "郁热"}',4,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('quality','quality_05','重着','','[]','{"nature": "湿阻"}',5,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('quality','quality_06','游走','','[]','{"nature": "风"}',6,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('quality','quality_07','隐痛喜按','','[]','{"nature": "虚"}',7,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('quality','quality_08','剧痛拒按','','[]','{"nature": "实"}',8,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('nature','nature_01','经气不足','','[]','{"mech": "{M}经气不足，经脉失养，不荣则痛"}',1,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('nature','nature_02','气滞','','[]','{"mech": "{M}气机郁滞，经气不畅，通则不痛"}',2,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('nature','nature_03','血瘀','','[]','{"mech": "瘀阻{M}，络脉不通，不通则痛"}',3,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('nature','nature_04','寒凝','','[]','{"mech": "寒凝{M}，经气痹阻，不通则痛"}',4,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('nature','nature_05','湿阻','','[]','{"mech": "湿滞{M}，经气困阻，重着而痛"}',5,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('nature','nature_06','郁热','','[]','{"mech": "郁热循{M}上扰，经气壅滞"}',6,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('nature','nature_07','气血两虚','','[]','{"mech": "气血两虚，{M}失于濡养"}',7,1,'seed');
INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin) VALUES('nature','nature_08','经筋拘急','','[]','{"mech": "{M}经筋拘急，筋结痹阻，以痛为输"}',8,1,'seed');

-- ---------- 经络主数据 ----------
INSERT INTO meridian(code,name,short,six,color,sort) VALUES('LU','手太阴肺经','肺经','taiyin','#b3743c',1);
INSERT INTO meridian(code,name,short,six,color,sort) VALUES('PC','手厥阴心包经','心包经','jueyin','#3f9d4e',2);
INSERT INTO meridian(code,name,short,six,color,sort) VALUES('HT','手少阴心经','心经','shaoyin','#d84339',3);
INSERT INTO meridian(code,name,short,six,color,sort) VALUES('LI','手阳明大肠经','大肠经','yangming','#dfa112',4);
INSERT INTO meridian(code,name,short,six,color,sort) VALUES('TE','手少阳三焦经','三焦经','shaoyang','#0fa3a8',5);
INSERT INTO meridian(code,name,short,six,color,sort) VALUES('SI','手太阳小肠经','小肠经','taiyang','#4c6ef5',6);
INSERT INTO meridian(code,name,short,six,color,sort) VALUES('ST','足阳明胃经','胃经','yangming','#dfa112',7);
INSERT INTO meridian(code,name,short,six,color,sort) VALUES('SP','足太阴脾经','脾经','taiyin','#b3743c',8);
INSERT INTO meridian(code,name,short,six,color,sort) VALUES('LR','足厥阴肝经','肝经','jueyin','#3f9d4e',9);
INSERT INTO meridian(code,name,short,six,color,sort) VALUES('KI','足少阴肾经','肾经','shaoyin','#d84339',10);
INSERT INTO meridian(code,name,short,six,color,sort) VALUES('BL','足太阳膀胱经','膀胱经','taiyang','#4c6ef5',11);
INSERT INTO meridian(code,name,short,six,color,sort) VALUES('GB','足少阳胆经','胆经','shaoyang','#0fa3a8',12);
INSERT INTO meridian(code,name,short,six,color,sort) VALUES('CV','任脉','任脉','ren','#7048e8',13);
INSERT INTO meridian(code,name,short,six,color,sort) VALUES('GV','督脉','督脉','du','#c2402f',14);
INSERT INTO meridian(code,name,short,six,color,sort) VALUES('CH','冲脉','冲脉','qijing','#8a63d2',15);
INSERT INTO meridian(code,name,short,six,color,sort) VALUES('DAI','带脉','带脉','qijing','#8a63d2',16);
INSERT INTO meridian(code,name,short,six,color,sort) VALUES('YINQ','阴跷脉','阴跷','qijing','#8a63d2',17);
INSERT INTO meridian(code,name,short,six,color,sort) VALUES('YANGQ','阳跷脉','阳跷','qijing','#8a63d2',18);
INSERT INTO meridian(code,name,short,six,color,sort) VALUES('YINW','阴维脉','阴维','qijing','#8a63d2',19);
INSERT INTO meridian(code,name,short,six,color,sort) VALUES('YANGW','阳维脉','阳维','qijing','#8a63d2',20);

-- ---------- 以后新增内容：只插记录，不改代码 ----------
-- 例：新增一个症状分区（下拉项 + 归经提示 + 关联经脉），一条 INSERT 即可：
-- INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,origin)
-- VALUES('region','region_sacrum','骶尾 / 会阴','督脉与太阳经筋所过，久坐劳损多见',
--         '["GV","BL","CV"]','{}',25,'user');
--
-- 停用旧项（不要 DELETE，历史病例还要读到 label）：
-- UPDATE dict_item SET enabled=0 WHERE group_code='region' AND code='region_24';
--
-- 按经脉反查有哪些分区（JSON 数组用 json_each 展开）：
-- SELECT i.label FROM dict_item i, json_each(i.meridians_json) j
--  WHERE i.group_code='region' AND i.enabled=1 AND j.value='GB';

