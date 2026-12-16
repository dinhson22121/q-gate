use serde_json::{Value, json};

use super::flow::Flow;

pub fn valid_flow_json() -> Value {
    json!({
        "title": "Buy one and confirm the stock drop",
        "steps": [
            {"id": "open_shop", "title": "Open the shop", "action": {"kind": "open_page", "path": "/shop"}},
            {"id": "fill_email", "title": "Enter email", "action": {"kind": "fill", "target": {"label": {"text": "Email"}}, "value": "buyer@example.com"}},
            {"id": "click_buy", "title": "Press Buy", "action": {"kind": "click", "target": {"role": {"role": "button", "name": "Buy"}}}},
            {"id": "order", "title": "Create the order", "action": {"kind": "api_call", "request": {"method": "POST", "path": "/api/orders", "headers": {"accept": "application/json"}, "body": {"qty": 1}}}},
            {"id": "remember_order", "title": "Remember the order id", "action": {"kind": "remember", "name": "order_id", "step": "order", "pointer": "/id"}},
            {"id": "order_status", "title": "Order accepted", "action": {"kind": "check", "check": {"type": "status_is", "step": "order", "status": 201}}},
            {"id": "order_state", "title": "Order is created", "action": {"kind": "check", "check": {"type": "value_is", "step": "order", "pointer": "/state", "expected": {"literal": {"value": "created"}}}}},
            {"id": "thanks", "title": "Thanks shown", "action": {"kind": "check", "check": {"type": "text_visible", "text": "Thanks for your order"}}},
            {"id": "read_stock", "title": "Read stock", "action": {"kind": "api_call", "request": {"method": "GET", "path": "/api/stock/42"}}},
            {"id": "remember_stock", "title": "Remember stock", "action": {"kind": "remember", "name": "stock_before", "step": "read_stock", "pointer": "/quantity"}},
            {"id": "wait_stock", "title": "Stock dropped by one", "action": {"kind": "wait_until", "request": {"method": "GET", "path": "/api/stock/42"}, "pointer": "/quantity", "expected": {"remembered": {"name": "stock_before", "plus": -1}}, "timeout_secs": 10}}
        ]
    })
}

pub fn valid_flow() -> Flow {
    serde_json::from_value(valid_flow_json()).unwrap()
}
