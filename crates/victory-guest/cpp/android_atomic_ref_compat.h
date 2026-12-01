#pragma once
#ifdef __cplusplus
#include <atomic>
#include <cstddef>
#include <type_traits>

#if !defined(__cpp_lib_atomic_ref) && defined(_LIBCPP_VERSION) && (_LIBCPP_VERSION < 190000)
namespace std {

template <class T>
class atomic_ref {
  static_assert(std::is_trivially_copyable_v<T>, "atomic_ref requires trivially copyable T");
  T* ptr_;

  static constexpr int to_order(memory_order m) noexcept {
    switch (m) {
      case memory_order::relaxed: return __ATOMIC_RELAXED;
      case memory_order::consume: return __ATOMIC_CONSUME;
      case memory_order::acquire: return __ATOMIC_ACQUIRE;
      case memory_order::release: return __ATOMIC_RELEASE;
      case memory_order::acq_rel: return __ATOMIC_ACQ_REL;
      case memory_order::seq_cst: return __ATOMIC_SEQ_CST;
    }
    return __ATOMIC_SEQ_CST;
  }

  static constexpr int fail_order(memory_order m) noexcept {
    switch (m) {
      case memory_order::acq_rel: return __ATOMIC_ACQUIRE;
      case memory_order::release: return __ATOMIC_RELAXED;
      default: return to_order(m);
    }
  }

public:
  using value_type = T;
  static constexpr bool is_always_lock_free = __atomic_always_lock_free(sizeof(T), 0);
  static constexpr size_t required_alignment = alignof(T);

  explicit atomic_ref(T& obj) noexcept : ptr_(&obj) {}
  atomic_ref(const atomic_ref&) noexcept = default;
  atomic_ref& operator=(const atomic_ref&) = delete;

  bool is_lock_free() const noexcept { return __atomic_is_lock_free(sizeof(T), ptr_); }
  void store(T desired, memory_order order = memory_order::seq_cst) const noexcept {
    __atomic_store(ptr_, &desired, to_order(order));
  }
  T load(memory_order order = memory_order::seq_cst) const noexcept {
    T out{};
    __atomic_load(ptr_, &out, to_order(order));
    return out;
  }
  T exchange(T desired, memory_order order = memory_order::seq_cst) const noexcept {
    T out{};
    __atomic_exchange(ptr_, &desired, &out, to_order(order));
    return out;
  }
  bool compare_exchange_weak(T& expected, T desired, memory_order success, memory_order failure) const noexcept {
    return __atomic_compare_exchange(ptr_, &expected, &desired, true, to_order(success), to_order(failure));
  }
  bool compare_exchange_weak(T& expected, T desired, memory_order order = memory_order::seq_cst) const noexcept {
    return __atomic_compare_exchange(ptr_, &expected, &desired, true, to_order(order), fail_order(order));
  }
  bool compare_exchange_strong(T& expected, T desired, memory_order success, memory_order failure) const noexcept {
    return __atomic_compare_exchange(ptr_, &expected, &desired, false, to_order(success), to_order(failure));
  }
  bool compare_exchange_strong(T& expected, T desired, memory_order order = memory_order::seq_cst) const noexcept {
    return __atomic_compare_exchange(ptr_, &expected, &desired, false, to_order(order), fail_order(order));
  }

  operator T() const noexcept { return load(); }
  T operator=(T desired) const noexcept { store(desired); return desired; }

  T fetch_add(T arg, memory_order order = memory_order::seq_cst) const noexcept {
    return __atomic_fetch_add(ptr_, arg, to_order(order));
  }
  T fetch_sub(T arg, memory_order order = memory_order::seq_cst) const noexcept {
    return __atomic_fetch_sub(ptr_, arg, to_order(order));
  }
  T fetch_and(T arg, memory_order order = memory_order::seq_cst) const noexcept {
    return __atomic_fetch_and(ptr_, arg, to_order(order));
  }
  T fetch_or(T arg, memory_order order = memory_order::seq_cst) const noexcept {
    return __atomic_fetch_or(ptr_, arg, to_order(order));
  }
  T fetch_xor(T arg, memory_order order = memory_order::seq_cst) const noexcept {
    return __atomic_fetch_xor(ptr_, arg, to_order(order));
  }

  T operator++() const noexcept { return fetch_add(1) + 1; }
  T operator++(int) const noexcept { return fetch_add(1); }
  T operator--() const noexcept { return fetch_sub(1) - 1; }
  T operator--(int) const noexcept { return fetch_sub(1); }
  T operator+=(T arg) const noexcept { return fetch_add(arg) + arg; }
  T operator-=(T arg) const noexcept { return fetch_sub(arg) - arg; }
  T operator&=(T arg) const noexcept { return fetch_and(arg) & arg; }
  T operator|=(T arg) const noexcept { return fetch_or(arg) | arg; }
  T operator^=(T arg) const noexcept { return fetch_xor(arg) ^ arg; }
};

} // namespace std
#endif
#endif

#if defined(__ANDROID__)
#include <malloc.h>
#include <sys/syscall.h>
#include <unistd.h>
static inline void* valloc(size_t size) {
  return memalign(4096, size);
}
static inline ssize_t getdents64(int fd, void* dirp, size_t count) {
  return syscall(SYS_getdents64, fd, dirp, count);
}
#endif
