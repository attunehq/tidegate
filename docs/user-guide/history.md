---
title: "History"
summary: "The History page logs every change to your organization's configuration, including who made it and when."
order: 17
---

# History

**Settings > History** keeps an immutable log of every change to your organization's apps, meters,
prices, budgets, API keys, and membership (newest first), showing what changed, who made it, and
when. User-initiated actions show the person's name or email; API-key actions show the key's name;
and automated actions (such as scheduled jobs or default meter updates) show the system label.

History entries cannot be edited or deleted. Each record captures relevant details, such as a
budget limit's value before and after a change. Deleting a meter also logs the cascading removal
of its budgets and prices as separate entries, and deleting an app logs the removal of its
budgets. Budgets appear by name, using the name at the time for creation and removal events, and
their current name (or final name, if removed) for all other events.

Reservations and settlements are spend data rather than configuration changes, so they don't
appear in History; view them through Budgets and Spend instead.
