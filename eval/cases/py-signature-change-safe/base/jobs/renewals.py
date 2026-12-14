from billing.charges import charge


def renew_all(entries, accounts):
    for account in accounts:
        if account["active"]:
            charge(entries, account["id"], account["plan_price_cents"])
