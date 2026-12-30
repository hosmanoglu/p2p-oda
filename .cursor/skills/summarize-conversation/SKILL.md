---
name: summarize-conversation
description: >-
  Konuşmayı kısa handoff özetine çevirip .cursor/CONTEXT.md günceller (zucder esinli).
  Kullanıcı /summarize-conversation, "context özetle" veya "yeni chat için özet" derse kullan.
---

# Summarize Conversation

1. Bu konuşmadan yalnızca devam için gerekli bilgiyi çıkar (en fazla ~25 satır).
2. `.cursor/CONTEXT.md` içindeki **Handoff** bölümünü güncelle.
3. Kod/diff yapıştırma; dosya ve commit hash referansı yeter.

## Şablon
```markdown
## Handoff
**Yapıldı:** ...
**Kararlar:** ...
**Son commit:** ...
**Açık iş:** ...
**Test durumu:** ...
```
