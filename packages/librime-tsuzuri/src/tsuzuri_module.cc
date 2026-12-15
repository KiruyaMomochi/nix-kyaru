#include "tsuzuri_filter.h"

#include <rime/common.h>
#include <rime/registry.h>
#include <rime_api.h>

static void rime_tsuzuri_initialize() {
  using namespace rime;
  Registry& r = Registry::instance();
  r.Register("tsuzuri_filter", new Component<TsuzuriFilter>);
}

static void rime_tsuzuri_finalize() {}

RIME_REGISTER_MODULE(tsuzuri)
