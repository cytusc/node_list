# 写入与字段删减

| 退役对象 | 替代 | 对现有库 |
| --- | --- | --- |
| node_explorer_exits.pinned_country / pinned_attributes | 只连接当前验证出口 IP 的唯一属性副本 | 27 不读不写，已经存在的列维护到物理清理 |
| node_explorer_exit_attempts.payload / checked_at | 当前出口事实只写 exits；调度只用 incarnation、digest、next_at | 新库不创建副本，旧列保留至 028 |
| node_explorer_attribute_attempts.checked_at | 只用 next_at；分类/风险/归属成功时间各自保存在属性记录 | 新库不创建，旧列保留至 028 |
| node_explorer_node_registry.last_available_at（legacy） | 当前是否可用、实际最近成功时间由当前连通性结论确定 | 27 不读不写，旧列保留至 028 |
| node_explorer_source_occurrences / node_explorer_source_batches（legacy） | 按来源保存最新摘要及状态 + 当前来源-身份关系，不记录过去每条位置/名字 | 27 不创建/更新，不自动删旧历史；028 需另行确认 |

清理前应只读核对旧列非空数及依赖、旧 pin 属性没有活跃引用（没有全局属性的归档样本不能当成新出口补值）、旧批次的留存计划与完整备份可读性。当前只记录一份属性事实；IP 切换时旧信息只作为历史证据存在，不再复制附到新地址。
