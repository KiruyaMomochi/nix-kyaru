#include "tsuzuri_filter.h"

#include <cstdlib>
#include <sys/stat.h>
#include <yaml-cpp/yaml.h>
#include <rime/candidate.h>
#include <rime/context.h>
#include <rime/engine.h>
#include <rime/segmentation.h>
#include <rime/translation.h>

namespace rime {

namespace {

string ResolveQueuePath() {
  if (const char* env_p = std::getenv("TSUZURI_QUEUE_PATH")) {
    if (*env_p)
      return string(env_p);
  }
  if (const char* xdg = std::getenv("XDG_RUNTIME_DIR")) {
    if (*xdg)
      return string(xdg) + "/tsuzuri/queue.json";
  }
  return string();
}

// Wraps an upstream Translation while promoting or inserting an injected candidate
// at `target_slot` (0 for #1 target mode, 1 for #2 queue mode) and deduplicating text.
class InjectedTranslation : public Translation {
 public:
  InjectedTranslation(an<Translation> upstream,
                      an<Candidate> injected,
                      size_t target_slot)
      : upstream_(std::move(upstream)),
        injected_(std::move(injected)),
        target_slot_(target_slot) {
    Advance();
  }

  bool Next() override {
    if (exhausted())
      return false;
    if (showing_injected_) {
      showing_injected_ = false;
      injected_emitted_ = true;
    } else if (upstream_ && !upstream_->exhausted()) {
      upstream_->Next();
    }
    ++emitted_count_;
    Advance();
    return !exhausted();
  }

  an<Candidate> Peek() override {
    if (exhausted())
      return nullptr;
    return showing_injected_ ? injected_ : current_upstream_;
  }

 private:
  void SkipDuplicates() {
    while (upstream_ && !upstream_->exhausted()) {
      auto c = upstream_->Peek();
      if (!c) {
        upstream_->Next();
        continue;
      }
      if (injected_ && c->text() == injected_->text()) {
        upstream_->Next();
        continue;
      }
      current_upstream_ = c;
      return;
    }
    current_upstream_.reset();
  }

  void Advance() {
    current_upstream_.reset();
    SkipDuplicates();

    if (!injected_emitted_ && injected_) {
      if (current_upstream_ && injected_->preedit().empty() &&
          !current_upstream_->preedit().empty()) {
        if (auto simple = As<SimpleCandidate>(injected_)) {
          simple->set_preedit(current_upstream_->preedit());
        }
      }
      if (emitted_count_ >= target_slot_ || !current_upstream_) {
        showing_injected_ = true;
        set_exhausted(false);
        return;
      }
    }
    showing_injected_ = false;
    set_exhausted(!current_upstream_);
  }

  an<Translation> upstream_;
  an<Candidate> injected_;
  an<Candidate> current_upstream_;
  size_t target_slot_ = 0;
  size_t emitted_count_ = 0;
  bool showing_injected_ = false;
  bool injected_emitted_ = false;
};

}  // namespace

TsuzuriFilter::TsuzuriFilter(const Ticket& ticket) : Filter(ticket) {
  if (engine_ && engine_->context()) {
    commit_conn_ = engine_->context()->commit_notifier().connect(
        [this](Context* ctx) { OnCommit(ctx); });
  }
}

TsuzuriFilter::~TsuzuriFilter() {
  commit_conn_.disconnect();
}

bool TsuzuriFilter::AppliesToSegment(Segment* segment) {
  if (segment) {
    seg_start_ = segment->start;
    seg_end_ = segment->end;
  }
  return true;
}

void TsuzuriFilter::OnCommit(Context* ctx) {
  if (!ctx || queue_items_.empty())
    return;
  const string committed = ctx->GetCommitText();
  if (committed.empty())
    return;
  for (const auto& item : queue_items_) {
    if (!item.id.empty() && item.text == committed) {
      consumed_ids_.insert(item.id);
    }
  }
}

void TsuzuriFilter::RefreshQueueIfChanged(const string& queue_path) {
  if (queue_path.empty()) {
    queue_items_.clear();
    return;
  }
  struct stat st {};
  if (::stat(queue_path.c_str(), &st) != 0) {
    queue_items_.clear();
    cached_mtime_sec_ = -1;
    cached_mtime_nsec_ = -1;
    return;
  }
  const int64_t sec = static_cast<int64_t>(st.st_mtim.tv_sec);
  const int64_t nsec = static_cast<int64_t>(st.st_mtim.tv_nsec);
  if (queue_path == cached_path_ && sec == cached_mtime_sec_ &&
      nsec == cached_mtime_nsec_) {
    return;
  }
  cached_path_ = queue_path;
  cached_mtime_sec_ = sec;
  cached_mtime_nsec_ = nsec;
  queue_items_.clear();

  try {
    YAML::Node root = YAML::LoadFile(queue_path);
    auto parse_one = [&](const YAML::Node& n) {
      if (!n.IsMap() || !n["text"])
        return;
      TsuzuriQueueItem item;
      item.text = n["text"].as<std::string>("");
      if (item.text.empty())
        return;
      if (n["id"])
        item.id = n["id"].as<std::string>("");
      if (n["comment"])
        item.comment = n["comment"].as<std::string>("");
      if (n["expires_at"])
        item.expires_at = n["expires_at"].as<int64_t>(0);
      queue_items_.push_back(std::move(item));
    };
    if (root.IsSequence()) {
      for (const auto& elem : root)
        parse_one(elem);
    } else if (root.IsMap()) {
      parse_one(root);
    }
  } catch (...) {
    queue_items_.clear();
  }
}

const TsuzuriQueueItem* TsuzuriFilter::ActiveQueueItem() {
  const string path = ResolveQueuePath();
  RefreshQueueIfChanged(path);
  if (queue_items_.empty())
    return nullptr;
  const int64_t now = static_cast<int64_t>(std::time(nullptr));
  for (const auto& item : queue_items_) {
    if (item.expires_at > 0 && now >= item.expires_at)
      continue;
    if (!item.id.empty() && consumed_ids_.count(item.id) > 0)
      continue;
    return &item;
  }
  return nullptr;
}

an<Translation> TsuzuriFilter::Apply(an<Translation> translation,
                                     CandidateList*) {
  if (!engine_ || !engine_->context() || seg_end_ <= seg_start_)
    return translation;

  // 1. In-process target mode (`set_property(session, "tsuzuri_target", "...")`) -> slot #1 (index 0).
  const string target = engine_->context()->get_property("tsuzuri_target");
  if (!target.empty()) {
    auto cand = New<SimpleCandidate>("tsuzuri", seg_start_, seg_end_, target);
    return New<InjectedTranslation>(translation, cand, /*target_slot=*/0);
  }

  // 2. Read-only external queue mode -> slot #2 (index 1).
  if (const TsuzuriQueueItem* item = ActiveQueueItem()) {
    auto cand = New<SimpleCandidate>("tsuzuri", seg_start_, seg_end_,
                                     item->text, item->comment);
    return New<InjectedTranslation>(translation, cand, /*target_slot=*/1);
  }

  return translation;
}

}  // namespace rime
