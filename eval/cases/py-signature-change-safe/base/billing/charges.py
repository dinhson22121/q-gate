def charge(entries, account_id, amount_cents):
    if amount_cents <= 0:
        raise ValueError("amount_cents must be positive")
    entry = {"account_id": account_id, "amount_cents": amount_cents}
    entries.append(entry)
    return entry
