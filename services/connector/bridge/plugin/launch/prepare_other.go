//go:build !unix

package launch

import "fmt"

func Prepare(s Spec) (*Prepared, error) { return nil, fmt.Errorf("unsupported platform") }
