#ifndef RIME_TSUZURI_FILTER_H_
#define RIME_TSUZURI_FILTER_H_

#include <ctime>
#include <string>
#include <unordered_set>
#include <vector>
#include <rime/common.h>
#include <rime/filter.h>

namespace rime {

class Context;

struct TsuzuriQueueItem {
  string id;
  string text;
  string comment;
  int64_t expires_at = 0;
};

class TsuzuriFilter : public Filter {
 public:
  explicit TsuzuriFilter(const Ticket& ticket);
  ~TsuzuriFilter() override;

  bool AppliesToSegment(Segment* segment) override;
  an<Translation> Apply(an<Translation> translation,
                        CandidateList* candidates) override;

 private:
  void OnCommit(Context* ctx);
  const TsuzuriQueueItem* ActiveQueueItem();
  void RefreshQueueIfChanged(const string& queue_path);

  size_t seg_start_ = 0;
  size_t seg_end_ = 0;
  connection commit_conn_;

  string cached_path_;
  int64_t cached_mtime_sec_ = -1;
  int64_t cached_mtime_nsec_ = -1;
  std::vector<TsuzuriQueueItem> queue_items_;
  std::unordered_set<std::string> consumed_ids_;
};

}  // namespace rime

#endif  // RIME_TSUZURI_FILTER_H_
