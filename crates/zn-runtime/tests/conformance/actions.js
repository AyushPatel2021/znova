// An action returns a write set; the host applies it in a savepoint.
export function mark_checked(batch, params) {
  const { id } = batch.cols;
  const ops = [];
  for (let i = 0; i < batch.length; i++) {
    ops.push({ op: "update", model: "sales:order", id: Number(id[i]), values: { checked_at: params.now } });
  }
  return { ops, messages: [`${batch.length} orders checked`] };
}

export function try_read() {
  return host.read("sales:order", [1], ["note"]);
}

// One write set creates an order and its lines: the lines name the order by its tmp label.
export function order_with_lines(batch, params) {
  const ops = [{ op: "create", model: "sales:order", tmp: "order", values: { note: params.note } }];
  for (let i = 0; i < 2; i++) {
    ops.push({ op: "create", model: "sales:order_line", tmp: `line${i}`, values: { order: { tmp: "order" } } });
  }
  ops.push({ op: "delete", model: "sales:order_line", id: { tmp: "line1" } });
  return { ops };
}

export function forward_label() {
  return { ops: [{ op: "delete", model: "sales:order", id: { tmp: "later" } }, { op: "create", model: "sales:order", tmp: "later", values: {} }] };
}

export function bad_op() {
  return { ops: [{ op: "upsert", model: "sales:order" }] };
}
